mod common;

use std::collections::HashMap;
use std::path::PathBuf;

use common::{fixture, json_eq, session_fixtures, str};
use oxidize_laravel::session::config::{ConfigError, php_slug};
use oxidize_laravel::session::{RequestCookies, Serialization, SessionValueError, login_key};
use oxidize_laravel::{PhpSessionConfig, PhpSessions, PhpValue};
use serde_json::Value;

fn config(vars: &[(&str, &str)]) -> PhpSessionConfig {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();

    PhpSessionConfig::from_lookup(|name| vars.get(name).cloned())
}

/// The variables a fixture was generated with.
fn fixture_vars(session: &Value, driver: &str) -> Vec<(&'static str, String)> {
    let previous: Vec<&str> = session["meta"]["keys"]["app_previous_keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap())
        .collect();

    vec![
        ("APP_KEY", str(session, "/meta/keys/app_key").to_owned()),
        ("APP_PREVIOUS_KEYS", previous.join(",")),
        ("APP_NAME", str(session, "/meta/app_name").to_owned()),
        ("SESSION_DRIVER", driver.to_owned()),
        (
            "SESSION_ENCRYPT",
            session["encrypted"].as_bool().unwrap().to_string(),
        ),
    ]
}

/// The cookie as the browser sends it back: the `name=value` part of `Set-Cookie`, still
/// URL-encoded.
fn sent(cookie: &Value) -> String {
    str(cookie, "/set_cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn cookies(pairs: &[String]) -> RequestCookies {
    let mut headers = laravel::axum::http::HeaderMap::new();
    headers.insert("cookie", pairs.join("; ").parse().unwrap());

    RequestCookies::from_headers(&headers)
}

fn generated_at(session: &Value) -> i64 {
    session["meta"]["generated_at_unix"].as_i64().unwrap()
}

#[test]
fn reads_php_env_names_and_defaults() {
    let defaults = config(&[]);
    assert_eq!(defaults.driver, "database");
    assert_eq!(defaults.lifetime, 120);
    assert!(!defaults.encrypt);
    assert_eq!(defaults.table, "sessions");
    assert_eq!(defaults.cookie_name().unwrap(), "laravel-session");
    assert_eq!(defaults.redis_prefix().unwrap(), "laravel-database-");
    assert_eq!(defaults.cache_prefix().unwrap(), "laravel-cache-");
    assert_eq!(defaults.serialization, Serialization::Auto);

    let named = config(&[("APP_NAME", "My Shop")]);
    assert_eq!(named.cookie_name().unwrap(), "my-shop-session");
    assert_eq!(named.redis_prefix().unwrap(), "my-shop-database-");
    assert_eq!(named.cache_prefix().unwrap(), "my-shop-cache-");

    let set = config(&[
        ("SESSION_DRIVER", "redis"),
        ("SESSION_LIFETIME", "30"),
        ("SESSION_ENCRYPT", "true"),
        ("SESSION_COOKIE", "shop_session"),
        ("SESSION_TABLE", "php_sessions"),
        ("SESSION_CONNECTION", "cache"),
        ("REDIS_PREFIX", ""),
        ("CACHE_PREFIX", "c:"),
    ]);
    assert_eq!(set.driver, "redis");
    assert_eq!(set.lifetime, 30);
    assert!(set.encrypt);
    assert_eq!(set.cookie_name().unwrap(), "shop_session");
    assert_eq!(set.table, "php_sessions");
    assert_eq!(set.connection.as_deref(), Some("cache"));
    assert_eq!(set.redis_prefix().unwrap(), "");
    assert_eq!(set.cache_prefix().unwrap(), "c:");
}

#[test]
fn oxidize_prefixed_variables_win() {
    let config = config(&[
        ("SESSION_DRIVER", "cookie"),
        ("SESSION_COOKIE", "shop_rust_session"),
        ("APP_NAME", "shop-rust"),
        ("OXIDIZE_SESSION_DRIVER", "database"),
        ("OXIDIZE_SESSION_COOKIE", "laravel-session"),
        ("OXIDIZE_APP_NAME", "Laravel"),
        ("APP_CIPHER", "aes-128-cbc"),
    ]);

    assert_eq!(config.driver, "database");
    assert_eq!(config.cookie_name().unwrap(), "laravel-session");
    assert_eq!(config.app_name, "Laravel");
    // The Rust app's APP_CIPHER is never the PHP app's...
    assert_eq!(config.app_cipher, None);
}

#[test]
fn follows_php_env_value_rules() {
    for (value, expected) in [
        ("true", true),
        ("(true)", true),
        ("1", true),
        ("yes", true),
        ("false", false),
        ("(false)", false),
        ("0", false),
        ("", false),
        ("empty", false),
    ] {
        assert_eq!(
            config(&[("SESSION_ENCRYPT", value)]).encrypt,
            expected,
            "SESSION_ENCRYPT={value}"
        );
    }

    assert_eq!(config(&[("SESSION_LIFETIME", "90min")]).lifetime, 90);
    assert_eq!(config(&[("SESSION_LIFETIME", "abc")]).lifetime, 0);
    assert_eq!(config(&[("SESSION_DRIVER", "null")]).driver, "database");
    assert_eq!(
        config(&[("SESSION_COOKIE", "(empty)")])
            .cookie_name()
            .unwrap(),
        ""
    );
}

#[test]
fn derives_names_from_app_name_like_str_slug() {
    let cookies = fixture("cookies.json");
    let examples = cookies["name_derivation"]["examples"].as_array().unwrap();
    assert!(examples.len() > 20);

    for example in examples {
        let name = str(example, "/app_name");
        // Greek and CJK transliterate differently from PHP, so they must be set explicitly...
        let supported = name
            .chars()
            .all(|c| !matches!(c as u32, 0x0370..=0x03FF | 0x2E80..));

        match php_slug(name) {
            Some(slug) => assert_eq!(slug, str(example, "/slug"), "{name:?}"),
            None => assert!(!supported, "{name:?} should be supported"),
        }
    }

    let cjk = config(&[("APP_NAME", "日本語 App")]);
    assert!(matches!(
        cjk.cookie_name(),
        Err(ConfigError::AppNameNotTransliterable { .. })
    ));
    assert_eq!(
        config(&[
            ("APP_NAME", "日本語 App"),
            ("SESSION_COOKIE", "app-session")
        ])
        .cookie_name()
        .unwrap(),
        "app-session"
    );
}

#[test]
fn builds_the_php_redis_connection() {
    let local = config(&[]);
    assert_eq!(
        local.redis.connection("default").unwrap(),
        ("redis://127.0.0.1:6379".to_owned(), 0)
    );
    assert_eq!(
        local.redis.connection("cache").unwrap(),
        ("redis://127.0.0.1:6379".to_owned(), 1)
    );

    let credentials = config(&[
        ("REDIS_HOST", "redis"),
        ("REDIS_PORT", "6380"),
        ("REDIS_PASSWORD", "p@ss"),
        ("REDIS_DB", "4"),
    ]);
    assert_eq!(
        credentials.redis.connection("default").unwrap(),
        ("redis://:p%40ss@redis:6380".to_owned(), 4)
    );

    let url = config(&[
        ("REDIS_URL", "tls://user:secret@redis.internal:6380"),
        ("REDIS_DB", "2"),
    ]);
    assert_eq!(
        url.redis.connection("default").unwrap(),
        ("rediss://user:secret@redis.internal:6380".to_owned(), 2)
    );

    // PhpRedisConnector::formatHost(): TLS as a scheme, or in the host...
    for tls in [
        &[
            ("REDIS_HOST", "tls://cache.internal"),
            ("REDIS_PORT", "6380"),
        ][..],
        &[
            ("REDIS_HOST", "cache.internal"),
            ("REDIS_PORT", "6380"),
            ("REDIS_SCHEME", "tls"),
        ][..],
        &[("REDIS_URL", "rediss://cache.internal:6380")][..],
        &[("REDIS_URL", "valkeys://cache.internal:6380")][..],
    ] {
        assert_eq!(
            config(tls).redis.connection("cache").unwrap(),
            ("rediss://cache.internal:6380".to_owned(), 1)
        );
    }
    assert_eq!(
        config(&[("REDIS_HOST", "tcp://redis")])
            .redis
            .connection("default")
            .unwrap()
            .0,
        "redis://redis:6379"
    );

    let url_database = config(&[
        ("REDIS_URL", "redis://redis.internal:6379/5"),
        ("REDIS_DB", "2"),
    ]);
    assert_eq!(
        url_database.redis.connection("default").unwrap(),
        ("redis://redis.internal:6379".to_owned(), 5)
    );

    assert!(matches!(
        local.redis.connection("sessions"),
        Err(ConfigError::UnknownRedisConnection(_))
    ));
}

#[test]
fn checks_the_configuration_when_building_the_reader() {
    let key = (
        "APP_KEY",
        "base64:7xnv+qtYMN9HBaGiNNQN/UjBwlytt0INouezsv606LU=",
    );

    assert!(matches!(
        PhpSessions::new(&config(&[key, ("SESSION_DRIVER", "memcached")])),
        Err(ConfigError::UnsupportedDriver(_))
    ));
    assert!(matches!(
        PhpSessions::new(&config(&[key, ("SESSION_DRIVER", "file")])),
        Err(ConfigError::MissingFilesPath)
    ));
    assert!(matches!(
        PhpSessions::new(&config(&[("SESSION_DRIVER", "cookie")])),
        Err(ConfigError::Key(_))
    ));
    let redis = PhpSessions::new(&config(&[
        key,
        ("SESSION_DRIVER", "redis"),
        ("SESSION_STORE", "memcached"),
    ]));
    #[cfg(feature = "redis")]
    assert!(matches!(redis, Err(ConfigError::UnsupportedStore(_))));
    #[cfg(not(feature = "redis"))]
    assert!(matches!(
        redis,
        Err(ConfigError::MissingFeature {
            driver: "redis",
            ..
        })
    ));

    #[cfg(not(feature = "database"))]
    assert!(matches!(
        PhpSessions::new(&config(&[key])),
        Err(ConfigError::MissingFeature {
            driver: "database",
            ..
        })
    ));
}

#[test]
fn computes_the_login_key_like_the_session_guard() {
    assert_eq!(
        login_key("web"),
        str(&fixture("auth.json"), "/session_login_key")
    );
}

#[laravel::test]
async fn reads_cookie_sessions() {
    for (name, session) in session_fixtures()
        .into_iter()
        .filter(|(_, session)| session["driver"] == "cookie")
    {
        let vars = fixture_vars(&session, "cookie");
        let vars: Vec<(&str, &str)> = vars
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let sessions = PhpSessions::new(&config(&vars)).unwrap();
        let cookies = cookies(&[
            sent(&session["session_cookie"]),
            sent(&session["storage"]["cookie"]),
        ]);

        let loaded = sessions
            .load_at(&cookies, generated_at(&session))
            .await
            .unwrap();
        assert_eq!(loaded.id(), Some(str(&session, "/session_id")), "{name}");
        assert_same_session(&loaded, &session, &name);

        let expires = session["storage"]["decoded"]["expires"].as_i64().unwrap();
        let expired = sessions.load_at(&cookies, expires + 1).await.unwrap();
        assert!(expired.is_empty(), "{name}");
        assert_eq!(expired.id(), Some(str(&session, "/session_id")));
    }
}

#[laravel::test]
async fn reads_file_sessions() {
    for (name, session) in session_fixtures()
        .into_iter()
        .filter(|(_, session)| session["driver"] == "file")
    {
        let directory = temp_dir(&name);
        std::fs::write(
            directory.join(str(&session, "/session_id")),
            str(&session, "/storage/contents"),
        )
        .unwrap();

        let mut vars = fixture_vars(&session, "file");
        vars.push(("OXIDIZE_SESSION_FILES", directory.display().to_string()));
        let vars: Vec<(&str, &str)> = vars
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let sessions = PhpSessions::new(&config(&vars)).unwrap();
        let cookies = cookies(&[sent(&session["session_cookie"])]);

        let now = unix_now();
        assert_same_session(
            &sessions.load_at(&cookies, now).await.unwrap(),
            &session,
            &name,
        );

        // FileSessionHandler::read() ignores files older than the lifetime...
        assert!(
            sessions
                .load_at(&cookies, now + 121 * 60)
                .await
                .unwrap()
                .is_empty(),
            "{name}"
        );
    }
}

#[laravel::test]
async fn treats_missing_and_tampered_cookies_as_no_session() {
    let session = fixture("sessions/cookie-json.json");
    let vars = fixture_vars(&session, "cookie");
    let vars: Vec<(&str, &str)> = vars
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let sessions = PhpSessions::new(&config(&vars)).unwrap();
    let now = generated_at(&session);

    let none = sessions.load_at(&cookies(&[]), now).await.unwrap();
    assert!(none.is_empty());
    assert_eq!(none.id(), None);

    let tampered = sent(&session["session_cookie"]).replacen("eyJ", "eyK", 1);
    assert_eq!(
        sessions
            .load_at(&cookies(&[tampered]), now)
            .await
            .unwrap()
            .id(),
        None
    );

    // A cookie under the session cookie's name, but encrypted for another cookie name...
    let data_cookie = sent(&session["storage"]["cookie"]);
    let moved = format!("laravel-session={}", data_cookie.split_once('=').unwrap().1);
    assert_eq!(
        sessions
            .load_at(&cookies(&[moved]), now)
            .await
            .unwrap()
            .id(),
        None
    );
}

#[laravel::test]
async fn reads_values_with_dot_notation() {
    let session = fixture("sessions/cookie-php.json");
    let vars = fixture_vars(&session, "cookie");
    let vars: Vec<(&str, &str)> = vars
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let sessions = PhpSessions::new(&config(&vars)).unwrap();
    let cookies = cookies(&[
        sent(&session["session_cookie"]),
        sent(&session["storage"]["cookie"]),
    ]);
    let loaded = sessions
        .load_at(&cookies, generated_at(&session))
        .await
        .unwrap();

    assert_eq!(
        loaded.get::<String>("cart.items.0.sku").unwrap().as_deref(),
        Some("TSHIRT-RED-M")
    );
    assert_eq!(loaded.get::<f64>("cart.items.1.price").unwrap(), Some(12.5));
    assert_eq!(
        loaded.get::<String>("cart.currency").unwrap().as_deref(),
        Some("PLN")
    );
    assert_eq!(
        loaded.get::<Value>("cart.coupon").unwrap(),
        Some(Value::Null)
    );
    assert_eq!(loaded.get::<String>("cart.items.9.sku").unwrap(), None);
    assert_eq!(loaded.get::<String>("cart.currency.code").unwrap(), None);
    assert_eq!(loaded.get::<i64>("visits").unwrap(), Some(42));
    assert_eq!(loaded.get::<f64>("discount_rate").unwrap(), Some(0.15));
    assert_eq!(loaded.get::<bool>("gift_wrap").unwrap(), Some(false));
    assert_eq!(
        loaded.get::<String>("_previous.route").unwrap().as_deref(),
        Some("cart")
    );

    assert!(loaded.has("cart.items"));
    assert!(loaded.has("gift_wrap"));
    assert!(!loaded.has("referrer"));
    assert!(!loaded.has("cart.coupon"));
    assert!(!loaded.has("missing"));

    assert_eq!(loaded.user_id::<i64>().unwrap(), Some(1));
    assert_eq!(loaded.user_id_for::<i64>("admin").unwrap(), None);
    assert_eq!(
        loaded.csrf_token(),
        Some(str(&session, "/attributes/_token").to_owned())
    );

    assert!(matches!(
        loaded.get::<String>("visits"),
        Err(SessionValueError::Type)
    ));
    assert!(matches!(
        loaded.get::<Value>("errors"),
        Err(SessionValueError::NotJson(_))
    ));
    assert!(matches!(loaded.value("errors"), Some(PhpValue::Object(_))));
}

/// Compares what Rust reads with the attributes PHP decoded. PHP-serialized fixtures describe
/// objects as `{"__class": ...}`, so those compare the plain values only.
fn assert_same_session(loaded: &oxidize_laravel::PhpSession, session: &Value, name: &str) {
    let attributes = &session["attributes"];

    if session["serialization"] == "json" {
        let ours = PhpValue::Array(loaded.all().to_vec()).to_json().unwrap();
        assert!(json_eq(&ours, attributes), "{name}: {ours} != {attributes}");
        return;
    }

    for key in [
        "_token",
        login_key("web").as_str(),
        "password_hash_web",
        "_flash",
        "cart",
        "visits",
        "discount_rate",
        "newsletter",
        "gift_wrap",
        "referrer",
        "_old_input",
        "status",
        "_previous",
    ] {
        let ours = loaded
            .get::<Value>(key)
            .unwrap()
            .unwrap_or_else(|| panic!("{name}: no {key}"));
        assert!(
            json_eq(&ours, &attributes[key]),
            "{name}: {key}: {ours} != {}",
            attributes[key]
        );
    }
    assert_eq!(
        loaded.all().len(),
        attributes.as_object().unwrap().len(),
        "{name}"
    );
}

fn temp_dir(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("oxidize-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();

    directory
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[cfg(feature = "database-sqlite")]
mod database {
    use laravel::db::{self, values};
    use laravel::prelude::*;
    use laravel::testing::prelude::*;
    use oxidize_laravel::{OxidizeServiceProvider, PhpSession};
    use serde_json::json;

    use super::*;

    async fn whoami(session: PhpSession) -> laravel::Result<Json<Value>> {
        Ok(Json(json!({
            "id": session.id(),
            "user_id": session.user_id::<i64>()?,
            "cart": session.get::<Value>("cart")?,
            "first_sku": session.get::<String>("cart.items.0.sku")?,
            "csrf_token": session.csrf_token(),
        })))
    }

    /// A Rust app with its own key, reading the PHP app's sessions from a SQLite file.
    fn app(name: &str, encrypt: bool) -> Application {
        let session = fixture("sessions/database-json.json");
        let database = temp_dir(name).join("database.sqlite");
        let _ = std::fs::remove_file(&database);

        let previous = session["meta"]["keys"]["app_previous_keys"][0]
            .as_str()
            .unwrap()
            .to_owned();

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                (
                    "DATABASE_URL",
                    format!("sqlite://{}?mode=rwc", database.display()),
                ),
                (
                    "OXIDIZE_APP_KEY",
                    str(&session, "/meta/keys/app_key").to_owned(),
                ),
                ("OXIDIZE_APP_PREVIOUS_KEYS", previous),
                ("OXIDIZE_APP_NAME", "Laravel".to_owned()),
                ("OXIDIZE_SESSION_DRIVER", "database".to_owned()),
                ("OXIDIZE_SESSION_ENCRYPT", encrypt.to_string()),
            ])
            .with_providers(|providers| {
                providers.add(OxidizeServiceProvider);
            })
            .with_routing(|routing, _| {
                routing.web(|route| {
                    route.get("/whoami", whoami);
                });
            })
            .create()
    }

    fn plain_app() -> Application {
        app("database-plain", false)
    }

    fn encrypted_app() -> Application {
        app("database-encrypted", true)
    }

    fn expiring_app() -> Application {
        app("database-expiring", false)
    }

    /// The `sessions` table from Laravel's `create_users_table` migration, holding the fixture's row.
    async fn store_row(session: &Value, last_activity: i64) {
        db::query!(
            "CREATE TABLE IF NOT EXISTS sessions (id varchar not null primary key, user_id integer, ip_address varchar, user_agent text, payload text not null, last_activity integer not null)"
        )
        .statement()
        .await
        .unwrap();

        let row = &session["storage"]["row"];
        db::table("sessions")
            .insert(values! {
                id: str(row, "/id").to_owned(),
                user_id: row["user_id"].as_i64(),
                ip_address: str(row, "/ip_address").to_owned(),
                user_agent: str(row, "/user_agent").to_owned(),
                payload: str(row, "/payload").to_owned(),
                last_activity: last_activity,
            })
            .await
            .unwrap();
    }

    async fn assert_reads(app: &Application, session: &Value) {
        let response = app
            .get("/whoami")
            .header("cookie", sent(&session["session_cookie"]))
            .await;
        response.assert_ok();

        let body = response.json();
        assert_eq!(body["id"], session["session_id"]);
        assert_eq!(body["user_id"], json!(1));
        assert_eq!(body["first_sku"], json!("TSHIRT-RED-M"));
        assert_eq!(body["csrf_token"], session["attributes"]["_token"]);
        assert!(json_eq(&body["cart"], &session["attributes"]["cart"]));
    }

    #[laravel::test(app = plain_app)]
    async fn reads_database_sessions_through_the_extractor(app: Application) {
        for name in ["sessions/database-php.json", "sessions/database-json.json"] {
            let session = fixture(name);
            store_row(&session, unix_now()).await;

            assert_reads(&app, &session).await;
        }
    }

    #[laravel::test(app = encrypted_app)]
    async fn reads_encrypted_database_sessions(app: Application) {
        for name in [
            "sessions/database-php-encrypted.json",
            "sessions/database-json-encrypted.json",
        ] {
            let session = fixture(name);
            store_row(&session, unix_now()).await;

            assert_reads(&app, &session).await;
        }
    }

    #[laravel::test(app = expiring_app)]
    async fn ignores_expired_database_sessions(app: Application) {
        let session = fixture("sessions/database-json.json");
        store_row(&session, unix_now() - 121 * 60).await;

        let body = app
            .get("/whoami")
            .header("cookie", sent(&session["session_cookie"]))
            .await
            .json();

        assert_eq!(body["id"], session["session_id"]);
        assert_eq!(body["user_id"], Value::Null);
        assert_eq!(body["cart"], Value::Null);
    }
}

#[laravel::test]
async fn cookie_session_writes_come_back_as_a_set_cookie() {
    let session = fixture("sessions/cookie-json.json");
    let mut vars = fixture_vars(&session, "cookie");
    vars.push(("OXIDIZE_SESSION_WRITES", "true".to_owned()));
    let vars: Vec<(&str, &str)> = vars
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let sessions = PhpSessions::new(&config(&vars)).unwrap();
    let request = cookies(&[
        sent(&session["session_cookie"]),
        sent(&session["storage"]["cookie"]),
    ]);
    let now = generated_at(&session);

    let loaded = sessions.load_at(&request, now).await.unwrap();
    loaded.put("cart.coupon", "RUST10").unwrap();
    let header = sessions
        .save_at(&loaded, &request, now)
        .await
        .unwrap()
        .expect("a Set-Cookie header");

    let id = str(&session, "/session_id");
    assert!(header.starts_with(&format!("{id}=")), "{header}");
    assert!(
        header.contains("Path=/") && header.contains("HttpOnly") && header.contains("SameSite=Lax"),
        "{header}"
    );
    assert!(header.contains("Max-Age=7200"), "{header}");

    // The browser replaces the data cookie with the new one and sends both cookies back...
    let sent_back = cookies(&[
        sent(&session["session_cookie"]),
        header.split(';').next().unwrap().to_owned(),
    ]);
    let reloaded = sessions.load_at(&sent_back, now).await.unwrap();
    assert_eq!(
        reloaded.get::<String>("cart.coupon").unwrap().as_deref(),
        Some("RUST10")
    );
    assert_eq!(reloaded.get::<i64>("visits").unwrap(), Some(42));
}
