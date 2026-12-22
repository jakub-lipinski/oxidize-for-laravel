//! `PhpCache` and `PhpThrottle` against `fixtures/cache/`, which PHP's own cache stores and
//! `ThrottleRequests` wrote.

mod common;

use common::{base64, fixture, str};
use oxidize_laravel::PhpValue;
use oxidize_laravel::cache::{decode_database, decode_redis, encode_database, redis_value};
use serde_json::Value;

/// What `Cache::get()` returned in PHP, as Oxidize reads it: numbers the Redis store keeps as
/// text come back as numbers, and binary strings are base64 in the fixture.
fn php_get(value: &Value) -> Value {
    match value {
        Value::String(text) => text
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| text.parse::<f64>().map(Value::from))
            .unwrap_or_else(|_| value.clone()),
        other => other.clone(),
    }
}

#[test]
fn writes_and_reads_redis_values_like_php() {
    let cache = fixture("cache/redis.json");

    for (name, entry) in cache["entries"].as_object().unwrap() {
        let raw = base64(str(entry, "/raw_base64"));
        let value = decode_redis(&raw).unwrap_or_else(|| panic!("{name} decodes"));

        // RedisStore::serialize() of the value PHP read back gives the same bytes...
        assert_eq!(redis_value(&value), raw, "{name}");

        if name == "binary" {
            assert_eq!(value, PhpValue::String(base64(str(entry, "/get/base64"))));
        } else if name != "numeric_string" {
            let json = value.to_json().unwrap();
            assert!(
                common::json_eq(&json, &php_get(&entry["get"])),
                "{name}: {json}"
            );
        }
    }

    // A numeric string is stored as a number, so it reads back as one...
    assert_eq!(
        decode_redis(&base64(str(&cache, "/entries/numeric_string/raw_base64"))),
        Some(PhpValue::Int(42))
    );
}

#[test]
fn writes_and_reads_database_values_like_php() {
    let cache = fixture("cache/database.json");
    assert_eq!(str(&cache, "/database_driver"), "sqlite");

    for (name, entry) in cache["entries"].as_object().unwrap() {
        let stored = str(entry, "/value");
        let value = decode_database(stored, true).unwrap_or_else(|| panic!("{name} decodes"));

        assert_eq!(encode_database(&value, true), stored, "{name}");

        if name == "binary" {
            assert_eq!(value, PhpValue::String(base64(str(entry, "/get/base64"))));
        } else {
            let json = value.to_json().unwrap();
            assert!(common::json_eq(&json, &entry["get"]), "{name}: {json}");
        }
    }

    // MySQL and SQL Server never base64-encode...
    let binary = decode_database(str(&cache, "/entries/binary/value"), true).unwrap();
    assert!(encode_database(&binary, false).starts_with("s:6:\""));
}

#[test]
fn php_locks_store_the_owner_as_is() {
    let locks = fixture("cache/locks.json");
    let redis = &locks["redis"];

    // RedisLock: SET name owner EX seconds NX, on the lock connection, which in a new app is not
    // the connection the cache values live on...
    assert_eq!(str(redis, "/lock_connection"), "default");
    assert_eq!(str(redis, "/values_connection"), "cache");
    assert_eq!(
        str(redis, "/stored_key"),
        format!(
            "{}{}{}",
            str(redis, "/connection_prefix"),
            str(redis, "/cache_prefix"),
            str(redis, "/name")
        )
    );
    assert_eq!(str(redis, "/raw"), str(redis, "/owner"));
    assert_eq!(str(redis, "/owner").len(), 16);
    assert!((1..=10).contains(&redis["ttl"].as_i64().unwrap()));
    assert_eq!(redis["without_duration_ttl"], -1);

    let database = &locks["database"];
    assert_eq!(str(database, "/lock_table"), "cache_locks");
    assert_eq!(
        str(database, "/stored_key"),
        format!(
            "{}{}",
            str(database, "/cache_prefix"),
            str(database, "/name")
        )
    );
    assert_eq!(str(database, "/row_owner"), str(database, "/owner"));
    assert!((10..=11).contains(&database["expiration_minus_now"].as_i64().unwrap()));
    assert!(
        (86_400..=86_401).contains(
            &database["without_duration_expiration_minus_now"]
                .as_i64()
                .unwrap()
        )
    );

    // Only the owner releases, on both stores...
    for store in [redis, database] {
        assert_eq!(store["acquired"], true);
        assert_eq!(store["acquired_again"], false);
        assert_eq!(store["released_by_other_owner"], false);
        assert_eq!(store["released_by_owner"], true);
    }
}

/// A manifest from before locks names no lock connection. Locking then fails with what to do,
/// instead of guessing a connection PHP may not lock on.
#[cfg(feature = "redis")]
#[tokio::test]
async fn locking_needs_a_manifest_that_names_the_lock_connection() {
    use oxidize_laravel::{PhpCache, PhpCacheConfig};
    use std::collections::BTreeMap;

    let config = PhpCacheConfig {
        default: "redis".to_owned(),
        limiter: None,
        prefix: Some("laravel-cache-".to_owned()),
        stores: BTreeMap::from([(
            "redis".to_owned(),
            serde_json::from_value(serde_json::json!({ "driver": "redis", "connection": "cache" }))
                .unwrap(),
        )]),
        database_drivers: BTreeMap::new(),
        database_default: "sqlite".to_owned(),
    };
    let cache = PhpCache::new(&config, "", "laravel-cache-");
    let lock = cache
        .lock("wallet:42", std::time::Duration::from_secs(10))
        .unwrap();

    let error = lock.acquire().await.unwrap_err().to_string();
    assert!(error.contains("php artisan oxidize:manifest"), "{error}");
}

#[cfg(feature = "database-sqlite")]
mod database {
    use std::time::Duration;

    use laravel::db::{self, col, values};
    use laravel::prelude::*;
    use laravel::testing::prelude::*;
    use oxidize_laravel::{OxidizeServiceProvider, PhpCache, PhpLimit, PhpThrottle};
    use serde_json::{Value, json};

    use super::common::{fixture, str};

    pub(super) const SHADOW_KEY: &str = "base64:7xnv+qtYMN9HBaGiNNQN/UjBwlytt0INouezsv606LU=";

    async fn ok() -> &'static str {
        "ok"
    }

    fn configure(name: &str) -> laravel::foundation::ApplicationBuilder {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let database = std::env::temp_dir().join(format!(
            "oxidize-cache-{}-{name}-{number}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&database);

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                (
                    "DATABASE_URL".to_owned(),
                    format!("sqlite://{}?mode=rwc", database.display()),
                ),
                ("OXIDIZE_APP_NAME".to_owned(), "Laravel".to_owned()),
                ("OXIDIZE_APP_KEY".to_owned(), SHADOW_KEY.to_owned()),
                ("OXIDIZE_SESSION_DRIVER".to_owned(), "database".to_owned()),
                ("OXIDIZE_CACHE_STORE".to_owned(), "database".to_owned()),
                ("OXIDIZE_DB_CONNECTION".to_owned(), "sqlite".to_owned()),
            ])
            .with_providers(|providers| {
                providers.add(OxidizeServiceProvider);
            })
            .with_routing(|routing, _| {
                routing.web(|route| {
                    route.get("/search", ok).middleware(PhpThrottle::new(3, 1));
                    route
                        .get("/prefixed", ok)
                        .middleware(PhpThrottle::new(3, 1).prefix("search"));
                    route.get("/api", ok).middleware(PhpThrottle::named(
                        "api",
                        PhpLimit::per_minute(3).by_user_or_ip(),
                    ));
                });
            })
    }

    fn cache_app() -> Application {
        configure("cache").create()
    }

    fn throttle_app() -> Application {
        configure("throttle").create()
    }

    pub(super) fn shadow_app() -> Application {
        configure("shadow").create()
    }

    pub(super) async fn tables_for_shadow() {
        tables().await;
    }

    /// Laravel's cache table (`0001_01_01_000001_create_cache_table.php`) and the session table
    /// the session middleware reads.
    async fn tables() {
        db::query!("CREATE TABLE cache (key varchar not null primary key, value text not null, expiration integer not null)")
            .statement()
            .await
            .unwrap();
        db::query!("CREATE TABLE sessions (id varchar not null primary key, user_id integer, ip_address varchar, user_agent text, payload text not null, last_activity integer not null)")
            .statement()
            .await
            .unwrap();
    }

    async fn stored(key: &str) -> Option<(String, i64)> {
        db::table("cache")
            .select(["value", "expiration"])
            .filter(col("key").eq(format!("laravel-cache-{key}")))
            .first()
            .await
            .unwrap()
    }

    /// Laravel's `cache_locks` table (`0001_01_01_000001_create_cache_table.php`).
    async fn lock_table() {
        db::query!("CREATE TABLE cache_locks (key varchar not null primary key, owner varchar not null, expiration integer not null)")
            .statement()
            .await
            .unwrap();
    }

    async fn lock_row(name: &str) -> Option<(String, i64)> {
        db::table("cache_locks")
            .select(["owner", "expiration"])
            .filter(col("key").eq(format!("laravel-cache-{name}")))
            .first()
            .await
            .unwrap()
    }

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[laravel::test(app = cache_app)]
    async fn locks_the_php_database_store_like_database_lock(app: Application) {
        let _ = app;
        lock_table().await;
        let cache = laravel::resolve::<PhpCache>().await.unwrap();
        let ten = Duration::from_secs(10);

        // The row DatabaseLock::acquire() inserts: prefixed key, owner, now plus the seconds...
        let lock = cache.lock("wallet:42", ten).unwrap();
        assert_eq!(lock.owner().len(), 16);
        assert!(lock.acquire().await.unwrap());
        let (owner, expiration) = lock_row("wallet:42").await.unwrap();
        assert_eq!(owner, lock.owner());
        assert!((expiration - now() - 10).abs() <= 1);

        // Another owner can't take it or release it; the owner taking it again refreshes it...
        assert!(
            !cache
                .lock("wallet:42", ten)
                .unwrap()
                .acquire()
                .await
                .unwrap()
        );
        let other = cache.restore_lock("wallet:42", "not-the-owner").unwrap();
        assert!(!other.release().await.unwrap());
        assert!(lock.acquire().await.unwrap());

        // ...and the owner, restored elsewhere, releases it...
        let restored = cache.restore_lock("wallet:42", lock.owner()).unwrap();
        assert!(restored.release().await.unwrap());
        assert_eq!(lock_row("wallet:42").await, None);
        assert!(!restored.release().await.unwrap());

        // An expired row, as PHP left it, is taken over...
        db::table("cache_locks")
            .insert(
                values! { key: "laravel-cache-game:7", owner: "php-owner", expiration: now() - 1 },
            )
            .await
            .unwrap();
        let lock = cache.lock("game:7", ten).unwrap();
        assert!(lock.acquire().await.unwrap());
        assert_eq!(lock_row("game:7").await.unwrap().0, lock.owner());

        // ...force_release() deletes whoever holds it, and no duration means lock_timeout...
        cache
            .restore_lock("game:7", "anyone")
            .unwrap()
            .force_release()
            .await
            .unwrap();
        assert_eq!(lock_row("game:7").await, None);
        assert!(
            cache
                .lock("game:7", Duration::ZERO)
                .unwrap()
                .acquire()
                .await
                .unwrap()
        );
        assert!((lock_row("game:7").await.unwrap().1 - now() - 86_400).abs() <= 1);

        // A part of a second is rounded up, not taken for "no duration"...
        let short = cache.lock("short", Duration::from_millis(500)).unwrap();
        assert!(short.acquire().await.unwrap());
        assert!((lock_row("short").await.unwrap().1 - now() - 1).abs() <= 1);

        // A lock PHP holds, as fixtures/cache/locks.json recorded it, blocks Rust until its owner
        // releases it...
        let php = fixture("cache/locks.json")["database"].clone();
        db::table("cache_locks")
            .insert(values! {
                key: str(&php, "/stored_key").to_owned(),
                owner: str(&php, "/row_owner").to_owned(),
                expiration: now() + 10,
            })
            .await
            .unwrap();
        let name = str(&php, "/name");
        assert!(!cache.lock(name, ten).unwrap().acquire().await.unwrap());
        let restored = cache.restore_lock(name, str(&php, "/owner")).unwrap();
        assert!(restored.release().await.unwrap());
        assert!(cache.lock(name, ten).unwrap().acquire().await.unwrap());
    }

    #[laravel::test(app = cache_app)]
    async fn reads_and_writes_the_php_database_store(app: Application) {
        let _ = app;
        tables().await;
        let fixture = fixture("cache/database.json");
        let cache = laravel::resolve::<PhpCache>().await.unwrap();

        // Rows as PHP wrote them read back as PHP read them...
        for (name, entry) in fixture["entries"].as_object().unwrap() {
            db::table("cache")
                .insert(values! {
                    key: str(entry, "/stored_key").to_owned(),
                    value: str(entry, "/value").to_owned(),
                    expiration: i64::MAX / 2,
                })
                .await
                .unwrap();

            if name != "binary" {
                let value: Option<Value> = cache.get(str(entry, "/key")).await.unwrap();
                assert!(
                    super::common::json_eq(&value.unwrap(), &entry["get"]),
                    "{name}"
                );
            }
        }

        // ...and Rust writes the same rows...
        let map = &fixture["entries"]["map"];
        cache
            .put("rust:map", &map["get"], Duration::from_secs(600))
            .await
            .unwrap();
        let (value, expiration) = stored("rust:map").await.unwrap();
        assert_eq!(value, str(map, "/value"));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!((now + 599..=now + 601).contains(&expiration));

        assert!(
            cache
                .add("rust:added", "first", Duration::from_secs(60))
                .await
                .unwrap()
        );
        assert!(
            !cache
                .add("rust:added", "second", Duration::from_secs(60))
                .await
                .unwrap()
        );
        assert_eq!(
            cache.get::<String>("rust:added").await.unwrap().as_deref(),
            Some("first")
        );

        // DatabaseStore::incrementOrDecrement()...
        cache
            .put("rust:counter", &5, Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(cache.increment("rust:counter", 3).await.unwrap(), Some(8));
        assert_eq!(
            stored("rust:counter").await.unwrap().0,
            str(&fixture, "/increment/value")
        );
        assert_eq!(cache.increment("rust:missing", 1).await.unwrap(), None);

        // An expired row counts as missing, and add() replaces it...
        db::table("cache")
            .filter(col("key").eq("laravel-cache-rust:added"))
            .update(values! { expiration: 1_i64 })
            .await
            .unwrap();
        assert_eq!(cache.get::<String>("rust:added").await.unwrap(), None);
        assert!(
            cache
                .add("rust:added", "again", Duration::from_secs(60))
                .await
                .unwrap()
        );

        let remembered: Vec<i64> = cache
            .remember("rust:remembered", Duration::from_secs(60), async || {
                Ok(vec![1, 2])
            })
            .await
            .unwrap();
        assert_eq!(remembered, vec![1, 2]);
        let cached: Vec<i64> = cache
            .remember("rust:remembered", Duration::from_secs(60), async || {
                Ok(vec![3])
            })
            .await
            .unwrap();
        assert_eq!(cached, vec![1, 2]);

        assert!(cache.forget("rust:remembered").await.unwrap());
        assert!(!cache.has("rust:remembered").await.unwrap());
        assert!(cache.store("memcached").is_err());
    }

    /// The requests of one fixture case: three allowed, then a 429.
    async fn assert_matches_php(app: &Application, path: &str, case: &Value) {
        let mut statuses = Vec::new();
        for expected in case["responses"].as_array().unwrap() {
            let response = app.get(path).with_ip([203, 0, 113, 7]).await;
            response.assert_status(expected["status"].as_u64().unwrap() as u16);

            for (name, value) in expected["headers"].as_object().unwrap() {
                let actual = response.header(name).unwrap_or_default().to_owned();
                match name.as_str() {
                    // Both are clock times...
                    "Retry-After" | "X-RateLimit-Reset" => assert!(!actual.is_empty(), "{name}"),
                    _ => assert_eq!(actual, value.as_str().unwrap(), "{path} {name}"),
                }
            }
            statuses.push(response.status().as_u16());
        }

        // The same keys and values PHP wrote...
        for (key, value) in case["values"].as_object().unwrap() {
            let (raw, expiration) = stored(key)
                .await
                .unwrap_or_else(|| panic!("{path} wrote {key}"));
            let expected = value["raw"].as_str().unwrap();
            if key.ends_with(":timer") {
                assert!(raw.starts_with("i:") && raw.ends_with(';'), "{raw}");
                let ends: i64 = raw[2..raw.len() - 1].parse().unwrap();
                assert_eq!(ends, expiration, "{key}");
            } else {
                assert_eq!(raw, expected, "{key}");
            }
        }
        assert_eq!(statuses, vec![200, 200, 200, 429], "{path}");
    }

    #[laravel::test(app = throttle_app)]
    async fn counts_like_php_throttle_requests(app: Application) {
        tables().await;
        let cases = &fixture("cache/rate-limiter.json")["stores"]["database"]["cases"];

        assert_matches_php(&app, "/search", &cases["guest"]).await;
        assert_matches_php(&app, "/prefixed", &cases["prefixed_guest"]).await;
        assert_matches_php(&app, "/api", &cases["named_guest"]).await;

        let body = app
            .get("/api")
            .with_ip([203, 0, 113, 7])
            .header("accept", "application/json")
            .await;
        body.assert_status(429);
        assert_eq!(body.json(), json!({ "message": "Too Many Attempts." }));

        // PHP counts every IPv6 address by itself, unlike Laravel Rust's own limits, which count
        // a /64 network together, so the shared counter must too...
        let neighbours = [
            [0x2001, 0xdb8, 0, 0, 0, 0, 0, 1],
            [0x2001, 0xdb8, 0, 0, 0, 0, 0, 2],
        ];
        for address in neighbours {
            for _ in 0..3 {
                app.get("/search").with_ip(address).await.assert_ok();
            }
            app.get("/search").with_ip(address).await.assert_status(429);
        }
        // sha1('|2001:db8::1')...
        let key = "e02c7843163a2427ebf02efddba20e9109d28927";
        assert_eq!(stored(key).await.unwrap().0, "i:3;");

        // A window whose timer expired starts over, as RateLimiter::tooManyAttempts() resets it...
        db::table("cache")
            .filter(col("key").like("%:timer"))
            .delete()
            .await
            .unwrap();
        app.get("/search")
            .with_ip([203, 0, 113, 7])
            .await
            .assert_ok();
    }
}

#[cfg(feature = "database-sqlite")]
mod shadow {
    use laravel::db::{self, col};
    use laravel::prelude::*;
    use laravel::testing::prelude::*;

    use super::database::{SHADOW_KEY, shadow_app, tables_for_shadow};

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[laravel::test(app = shadow_app)]
    async fn signed_copies_from_php_do_not_count(app: Application) {
        tables_for_shadow().await;
        let signed = oxidize_laravel::shadow::sign(SHADOW_KEY, "/search?q=mug", now());

        for _ in 0..3 {
            app.get("/search?q=mug")
                .with_ip([203, 0, 113, 7])
                .await
                .assert_ok();
        }
        // PHP counted the requests it copies, so Rust lets them through and leaves the counter...
        for _ in 0..2 {
            app.get("/search?q=mug")
                .with_ip([203, 0, 113, 7])
                .header("x-oxidize-shadow", &signed)
                .await
                .assert_ok();
        }
        let counter: Option<String> = db::table("cache")
            .filter(col("key").eq("laravel-cache-da15ed1a6fe5c8c880a768e31a9a97cebebd71ef"))
            .value("value")
            .await
            .unwrap();
        assert_eq!(counter.as_deref(), Some("i:3;"));

        // A signature for another path, or none, is an ordinary request...
        let other = oxidize_laravel::shadow::sign(SHADOW_KEY, "/other", now());
        app.get("/search?q=mug")
            .with_ip([203, 0, 113, 7])
            .header("x-oxidize-shadow", other)
            .await
            .assert_status(429);
    }
}
