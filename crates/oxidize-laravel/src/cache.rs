//! Reading and writing the PHP app's cache.
//!
//! [`PhpCache`] works on the PHP app's `redis` and `database` cache stores, with PHP's keys and
//! values: `serialize()` for everything except numbers, which the Redis store keeps as they
//! are, so `Cache::increment()` works on them (`Illuminate/Cache/RedisStore.php`, `serialize`),
//! and base64 for serialized values with a NUL byte on SQLite and PostgreSQL
//! (`Illuminate/Cache/DatabaseStore.php`, `serialize`). `fixtures/cache/` holds what PHP
//! writes for each kind of value.
//!
//! ```ignore
//! use oxidize_laravel::PhpCache;
//!
//! pub async fn index(cache: Inject<PhpCache>) -> laravel::Result<Json<Vec<Category>>> {
//!     // The same entry PHP reads with Cache::get('categories')...
//!     let categories = cache
//!         .remember("categories", Duration::from_secs(3600), || Category::all())
//!         .await?;
//!     Ok(Json(categories))
//! }
//! ```
//!
//! Values go through JSON on the Rust side, so a cache entry holding a PHP object, such as an
//! Eloquent model or a collection, can't be read as a Rust type. Read it with
//! [`PhpCache::get_value`], or cache arrays in PHP (`->toArray()`) for entries both apps use.
//!
//! The store comes from the manifest: `config('cache.default')`, or another store by name with
//! [`PhpCache::store`]. Only the `redis` and `database` drivers are supported. Each call that
//! writes, such as [`PhpCache::put`], is the opt-in: nothing writes to the PHP cache unless your
//! code asks for it.

// Without the redis and database features there's no store to build, and every method is unreachable.
#![cfg_attr(
    not(any(feature = "redis", feature = "database")),
    allow(unused_variables, unreachable_code, dead_code)
)]

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::env::Vars;
use crate::manifest::{CacheStore, Manifest};
use crate::php_serde::{self, PhpValue};

mod lock;
pub use lock::PhpLock;

/// The Redis connection Oxidize registers for a PHP Redis connection the cache uses.
pub(crate) fn redis_connection_name(php_connection: &str) -> String {
    format!("oxidize.php-cache.{php_connection}")
}

#[cfg(feature = "database")]
/// `Repository::FLEXIBLE_CREATED_KEY_PREFIX`, which `DatabaseStore::forget()` also deletes.
const FLEXIBLE_CREATED_KEY_PREFIX: &str = "illuminate:cache:flexible:created:";

/// The PHP app's cache settings: from the manifest, or, without one, from the same environment
/// variables and defaults as a Laravel 13 app's `config/cache.php`.
#[derive(Debug, Clone)]
pub struct PhpCacheConfig {
    /// `config('cache.default')`.
    pub default: String,
    /// `config('cache.limiter')`, the store `RateLimiter` and [`PhpThrottle`](crate::PhpThrottle)
    /// use, or `None` for the default store.
    pub limiter: Option<String>,
    /// `config('cache.prefix')`.
    pub prefix: Option<String>,
    /// The `database` and `redis` stores.
    pub stores: BTreeMap<String, CacheStore>,
    /// Database connection name to its driver (`sqlite`, `pgsql`, ...), which decides whether
    /// the database store base64-encodes values.
    pub database_drivers: BTreeMap<String, String>,
    /// `config('database.default')`.
    pub database_default: String,
}

impl PhpCacheConfig {
    pub fn from_env(env: &laravel::config::Env) -> Self {
        Self::from_lookup(|name| env.get::<String>(name))
    }

    /// From the manifest when there is one, or else from the environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        match Manifest::locate(&lookup) {
            Ok(Some(manifest)) => Self::from_manifest(&manifest),
            // PhpSessions reports a broken manifest at boot...
            _ => Self::from_environment(lookup),
        }
    }

    pub fn from_manifest(manifest: &Manifest) -> Self {
        Self {
            default: manifest
                .cache
                .default
                .clone()
                .unwrap_or_else(|| "database".to_owned()),
            limiter: manifest
                .cache
                .limiter
                .clone()
                .filter(|name| !name.is_empty()),
            prefix: Some(manifest.cache.prefix.clone()),
            stores: manifest.cache.stores.clone(),
            database_drivers: manifest
                .database
                .connections
                .iter()
                .filter_map(|(name, connection)| Some((name.clone(), connection.driver.clone()?)))
                .collect(),
            database_default: manifest.database.default.clone(),
        }
    }

    /// `config/cache.php` and `config/database.php` of a new Laravel 13 app, through `OXIDIZE_*`
    /// variables only: `CACHE_STORE` and `DB_CACHE_TABLE` in the Rust app's environment describe
    /// its own cache. `OXIDIZE_CACHE_STORE` (default `database`), `OXIDIZE_CACHE_LIMITER`,
    /// `OXIDIZE_DB_CACHE_CONNECTION`, `OXIDIZE_DB_CACHE_TABLE`, `OXIDIZE_DB_CACHE_LOCK_CONNECTION`,
    /// `OXIDIZE_DB_CACHE_LOCK_TABLE`, `OXIDIZE_REDIS_CACHE_CONNECTION`,
    /// `OXIDIZE_REDIS_CACHE_LOCK_CONNECTION` (default `default`) and `OXIDIZE_DB_CONNECTION` (default `sqlite`). The prefix is the session's
    /// `CACHE_PREFIX`.
    pub fn from_environment(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let vars = Vars(&lookup);
        let optional = |name| {
            vars.oxidize_only(name)
                .filter(|value: &String| !value.is_empty())
        };
        let database_default = optional("DB_CONNECTION").unwrap_or_else(|| "sqlite".to_owned());

        let mut stores = BTreeMap::new();
        stores.insert(
            "database".to_owned(),
            store(
                "database",
                optional("DB_CACHE_CONNECTION"),
                Some(optional("DB_CACHE_TABLE").unwrap_or_else(|| "cache".to_owned())),
                optional("DB_CACHE_LOCK_CONNECTION"),
                optional("DB_CACHE_LOCK_TABLE"),
            ),
        );
        stores.insert(
            "redis".to_owned(),
            store(
                "redis",
                Some(optional("REDIS_CACHE_CONNECTION").unwrap_or_else(|| "cache".to_owned())),
                None,
                Some(
                    optional("REDIS_CACHE_LOCK_CONNECTION").unwrap_or_else(|| "default".to_owned()),
                ),
                None,
            ),
        );

        Self {
            default: optional("CACHE_STORE").unwrap_or_else(|| "database".to_owned()),
            limiter: optional("CACHE_LIMITER"),
            prefix: None,
            stores,
            database_drivers: BTreeMap::from([(
                database_default.clone(),
                database_default.clone(),
            )]),
            database_default,
        }
    }

    /// The store `RateLimiter` uses.
    pub fn limiter_store(&self) -> &str {
        self.limiter.as_deref().unwrap_or(&self.default)
    }
}

fn store(
    driver: &str,
    connection: Option<String>,
    table: Option<String>,
    lock_connection: Option<String>,
    lock_table: Option<String>,
) -> CacheStore {
    serde_json::from_value(serde_json::json!({
        "driver": driver,
        "connection": connection,
        "table": table,
        "lock_connection": lock_connection,
        "lock_table": lock_table,
    }))
    .expect("a cache store from known fields")
}

/// The PHP app's cache. Take it in handlers as `Inject<PhpCache>`.
///
/// The methods without a store name use `config('cache.default')`. Keys are the ones PHP uses:
/// `cache.get("settings")` reads `Cache::get('settings')`.
pub struct PhpCache {
    default: String,
    limiter: String,
    stores: BTreeMap<String, PhpCacheStore>,
    /// Stores the manifest lists that Oxidize can't read, with the reason.
    unsupported: BTreeMap<String, String>,
}

impl fmt::Debug for PhpCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhpCache")
            .field("default", &self.default)
            .field("stores", &self.stores.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// One PHP cache store.
#[derive(Debug, Clone)]
pub struct PhpCacheStore {
    name: String,
    backend: Backend,
}

#[derive(Debug, Clone)]
enum Backend {
    /// `RedisStore`: the key is the phpredis prefix, the cache prefix and the key. Locks use the
    /// same key on `lock_connection`.
    #[cfg_attr(not(feature = "redis"), allow(dead_code))]
    Redis {
        connection: String,
        /// `None` when the manifest predates locks: locking then fails instead of guessing.
        lock_connection: Option<String>,
        prefix: String,
    },
    /// `DatabaseStore`: the `key` column holds the cache prefix and the key.
    #[cfg_attr(not(feature = "database"), allow(dead_code))]
    Database {
        connection: Option<String>,
        table: String,
        prefix: String,
        /// SQLite and PostgreSQL: base64 for serialized values with a NUL byte.
        base64: bool,
        lock_connection: Option<String>,
        lock_table: String,
        /// Seconds a lock taken without a duration lasts.
        lock_timeout: u64,
    },
}

/// A cache store that doesn't exist or that Oxidize can't read.
#[derive(Debug, thiserror::Error)]
#[error("the PHP cache store `{store}` can't be used: {reason}")]
pub struct UnknownCacheStore {
    store: String,
    reason: String,
}

impl PhpCache {
    /// Builds the stores. `redis_prefix` is phpredis' `OPT_PREFIX`
    /// (`config('database.redis.options.prefix')`) and `cache_prefix` the default
    /// `config('cache.prefix')`.
    pub fn new(config: &PhpCacheConfig, redis_prefix: &str, cache_prefix: &str) -> Self {
        let mut stores = BTreeMap::new();
        let mut unsupported = BTreeMap::new();

        for (name, store) in &config.stores {
            let prefix = store
                .prefix
                .clone()
                .unwrap_or_else(|| cache_prefix.to_owned());

            let backend = match store.driver.as_str() {
                "redis" if cfg!(feature = "redis") => Backend::Redis {
                    connection: redis_connection_name(
                        store.connection.as_deref().unwrap_or("default"),
                    ),
                    lock_connection: store.redis_lock_connection().map(redis_connection_name),
                    prefix: format!("{redis_prefix}{prefix}"),
                },
                "database" if cfg!(feature = "database") => {
                    let connection = store.connection.clone();
                    let driver = config
                        .database_drivers
                        .get(connection.as_deref().unwrap_or(&config.database_default))
                        .map(String::as_str)
                        .unwrap_or_default();

                    Backend::Database {
                        lock_connection: store.lock_connection.clone().or(connection.clone()),
                        connection,
                        table: store.table.clone().unwrap_or_else(|| "cache".to_owned()),
                        prefix,
                        base64: matches!(driver, "sqlite" | "pgsql"),
                        lock_table: store
                            .lock_table
                            .clone()
                            .unwrap_or_else(|| "cache_locks".to_owned()),
                        lock_timeout: store.lock_timeout.unwrap_or(86_400),
                    }
                }
                driver => {
                    unsupported.insert(
                        name.clone(),
                        format!("the crate was built without the `{driver}` feature"),
                    );
                    continue;
                }
            };

            stores.insert(
                name.clone(),
                PhpCacheStore {
                    name: name.clone(),
                    backend,
                },
            );
        }

        Self {
            default: config.default.clone(),
            limiter: config.limiter_store().to_owned(),
            stores,
            unsupported,
        }
    }

    /// Takes a store out of use, such as one on a Redis connection Oxidize can't reach.
    pub(crate) fn mark_unavailable(&mut self, store: &str, reason: String) {
        self.stores.remove(store);
        self.unsupported.insert(store.to_owned(), reason);
    }

    /// A store by its name in the PHP app's `config/cache.php`.
    pub fn store(&self, name: &str) -> Result<&PhpCacheStore, UnknownCacheStore> {
        self.stores.get(name).ok_or_else(|| UnknownCacheStore {
            store: name.to_owned(),
            reason: self.unsupported.get(name).cloned().unwrap_or_else(|| {
                "only `database` and `redis` stores are supported, and the manifest lists none by this name".to_owned()
            }),
        })
    }

    /// `config('cache.default')`.
    pub fn default_store(&self) -> Result<&PhpCacheStore, UnknownCacheStore> {
        self.store(&self.default)
    }

    /// The store `RateLimiter` uses: `config('cache.limiter')`, or the default store.
    pub fn limiter_store(&self) -> Result<&PhpCacheStore, UnknownCacheStore> {
        self.store(&self.limiter)
    }

    /// `Cache::get($key)` as a Rust type, through JSON.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> laravel::Result<Option<T>> {
        self.default_store()?.get(key).await
    }

    /// `Cache::get($key)` as PHP stores it.
    pub async fn get_value(&self, key: &str) -> laravel::Result<Option<PhpValue>> {
        self.default_store()?.get_value(key).await
    }

    /// `Cache::has($key)`.
    pub async fn has(&self, key: &str) -> laravel::Result<bool> {
        self.default_store()?.has(key).await
    }

    /// `Cache::put($key, $value, $ttl)`.
    pub async fn put<T: Serialize + ?Sized>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
    ) -> laravel::Result<()> {
        self.default_store()?.put(key, value, ttl).await
    }

    /// `Cache::add($key, $value, $ttl)`: stores the value only if the key is missing.
    pub async fn add<T: Serialize + ?Sized>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        self.default_store()?.add(key, value, ttl).await
    }

    /// `Cache::increment($key, $by)`.
    pub async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.default_store()?.increment(key, by).await
    }

    /// `Cache::forget($key)`.
    pub async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.default_store()?.forget(key).await
    }

    /// `Cache::remember($key, $ttl, $callback)`.
    pub async fn remember<T, F, Fut>(
        &self,
        key: &str,
        ttl: Duration,
        value: F,
    ) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        self.default_store()?.remember(key, ttl, value).await
    }

    /// `Cache::lock($name, $seconds)` on the default store.
    pub fn lock(&self, name: &str, duration: Duration) -> laravel::Result<PhpLock> {
        Ok(self.default_store()?.lock(name, duration))
    }

    /// `Cache::restoreLock($name, $owner)` on the default store.
    pub fn restore_lock(&self, name: &str, owner: &str) -> laravel::Result<PhpLock> {
        Ok(self.default_store()?.restore_lock(name, owner))
    }
}

impl PhpCacheStore {
    /// The store's name in `config/cache.php`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `Cache::get($key)` as a Rust type, through JSON. Numbers the Redis store keeps as text
    /// come back as numbers.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> laravel::Result<Option<T>> {
        let Some(value) = self.get_value(key).await? else {
            return Ok(None);
        };

        Ok(Some(from_php(&value)?))
    }

    /// `Cache::get($key)` as PHP stores it.
    pub async fn get_value(&self, key: &str) -> laravel::Result<Option<PhpValue>> {
        Ok(self.read(key).await?.map(|raw| raw.value))
    }

    /// `Cache::has($key)`: the key holds a value other than `null`.
    pub async fn has(&self, key: &str) -> laravel::Result<bool> {
        Ok(self
            .get_value(key)
            .await?
            .is_some_and(|value| value != PhpValue::Null))
    }

    /// `Cache::put($key, $value, $ttl)`. A zero TTL forgets the key, as in PHP.
    pub async fn put<T: Serialize + ?Sized>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
    ) -> laravel::Result<()> {
        self.put_value(key, &to_php(value)?, ttl).await
    }

    /// `Cache::put()` with a PHP value.
    pub async fn put_value(
        &self,
        key: &str,
        value: &PhpValue,
        ttl: Duration,
    ) -> laravel::Result<()> {
        // Repository::put(): a TTL of zero or less forgets the key...
        if ttl.as_secs() == 0 {
            self.forget(key).await?;
            return Ok(());
        }

        match &self.backend {
            #[cfg(feature = "redis")]
            Backend::Redis {
                connection, prefix, ..
            } => {
                laravel::redis::connection(connection)?
                    .command("SETEX")
                    .arg(format!("{prefix}{key}"))
                    .arg(ttl.as_secs().max(1))
                    .arg(redis_value(value))
                    .await
            }
            #[cfg(feature = "database")]
            Backend::Database { .. } => {
                use laravel::db::values;

                let (prefixed, stored) = self.database_row(key, value);
                self.table()
                    .upsert(
                        values! { key: prefixed, value: stored, expiration: expiration(ttl) },
                        ["key"],
                        ["value", "expiration"],
                    )
                    .await?;
                Ok(())
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("stores are built only for enabled features"),
        }
    }

    /// `Cache::add($key, $value, $ttl)`: stores the value only if the key is missing, and says
    /// whether it did.
    pub async fn add<T: Serialize + ?Sized>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        self.add_value(key, &to_php(value)?, ttl).await
    }

    /// `Cache::add()` with a PHP value.
    pub async fn add_value(
        &self,
        key: &str,
        value: &PhpValue,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        // Repository::add(): nothing is stored for a TTL of zero or less...
        if ttl.as_secs() == 0 {
            return Ok(false);
        }

        match &self.backend {
            #[cfg(feature = "redis")]
            Backend::Redis {
                connection, prefix, ..
            } => {
                // LuaScripts::add()...
                let added: Option<String> = laravel::redis::connection(connection)?
                    .command("SET")
                    .arg(format!("{prefix}{key}"))
                    .arg(redis_value(value))
                    .arg("EX")
                    .arg(ttl.as_secs().max(1))
                    .arg("NX")
                    .await?;
                Ok(added.is_some())
            }
            #[cfg(feature = "database")]
            Backend::Database { connection, .. } => {
                use laravel::db::{col, values};

                // DatabaseStore::add() reads first, which deletes an expired row...
                if self.read(key).await?.is_some() {
                    return Ok(false);
                }
                let (prefixed, stored) = self.database_row(key, value);
                self.table()
                    .filter(col("key").eq(prefixed.clone()) & col("expiration").le(unix_now()))
                    .delete()
                    .await?;

                // Run twice, the insert would find its own row and report the key as taken...
                let insert = self.table().insert_or_ignore(values! {
                    key: prefixed,
                    value: stored,
                    expiration: expiration(ttl),
                });
                let inserted = crate::db::at_most_once(connection.as_deref(), insert).await?;
                Ok(inserted > 0)
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("stores are built only for enabled features"),
        }
    }

    /// `Cache::increment($key, $by)`. Redis creates a missing key without a TTL, as `INCRBY`
    /// does for PHP; the database store returns `None` for a missing key or one that isn't a
    /// number.
    pub async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        match &self.backend {
            #[cfg(feature = "redis")]
            Backend::Redis {
                connection, prefix, ..
            } => Ok(Some(
                laravel::redis::connection(connection)?
                    .command("INCRBY")
                    .arg(format!("{prefix}{key}"))
                    .arg(by)
                    .await?,
            )),
            #[cfg(feature = "database")]
            Backend::Database {
                connection, prefix, ..
            } => {
                use laravel::db::{col, values};

                let prefixed = format!("{prefix}{key}");
                // DatabaseStore::incrementOrDecrement() locks the row; this updates it only if
                // nobody changed it since it was read, which is as safe next to PHP's lock...
                for _ in 0..16 {
                    let current: Option<String> = self
                        .table()
                        .filter(col("key").eq(prefixed.clone()))
                        .value("value")
                        .await?;
                    let Some(current) = current else {
                        return Ok(None);
                    };

                    let Some(number) = self
                        .decode_database(&current)
                        .and_then(|value| php_int_of(&value))
                    else {
                        return Ok(None);
                    };
                    let new = number.saturating_add(by);
                    let (_, stored) = self.database_row(key, &PhpValue::Int(new));

                    // Run twice, the update would miss its own new value and count again...
                    let update = self
                        .table()
                        .filter(col("key").eq(prefixed.clone()) & col("value").eq(current))
                        .update(values! { value: stored });
                    let updated = crate::db::at_most_once(connection.as_deref(), update).await?;
                    if updated > 0 {
                        return Ok(Some(new));
                    }
                }

                Err(laravel::Error::from(Contended(key.to_owned())))
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("stores are built only for enabled features"),
        }
    }

    /// `Cache::forget($key)`.
    pub async fn forget(&self, key: &str) -> laravel::Result<bool> {
        match &self.backend {
            #[cfg(feature = "redis")]
            Backend::Redis {
                connection, prefix, ..
            } => {
                let deleted: i64 = laravel::redis::connection(connection)?
                    .command("DEL")
                    .arg(format!("{prefix}{key}"))
                    .await?;
                Ok(deleted > 0)
            }
            #[cfg(feature = "database")]
            Backend::Database { prefix, .. } => {
                use laravel::db::col;

                // DatabaseStore::forgetMany() also deletes Cache::flexible()'s timestamp...
                self.table()
                    .filter(col("key").is_in([
                        format!("{prefix}{key}"),
                        format!("{prefix}{FLEXIBLE_CREATED_KEY_PREFIX}{key}"),
                    ]))
                    .delete()
                    .await?;
                Ok(true)
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("stores are built only for enabled features"),
        }
    }

    /// `Cache::remember($key, $ttl, $callback)`.
    pub async fn remember<T, F, Fut>(
        &self,
        key: &str,
        ttl: Duration,
        value: F,
    ) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        if let Some(cached) = self.get(key).await? {
            return Ok(cached);
        }

        let value = value().await?;
        self.put(key, &value, ttl).await?;
        Ok(value)
    }

    /// The stored value, if the key holds one that hasn't expired.
    async fn read(&self, key: &str) -> laravel::Result<Option<Raw>> {
        match &self.backend {
            #[cfg(feature = "redis")]
            Backend::Redis {
                connection, prefix, ..
            } => {
                use laravel::redis::client::AsyncCommands;

                let mut connection = laravel::redis::connection(connection)?;
                let value: Option<Vec<u8>> =
                    AsyncCommands::get(&mut connection, format!("{prefix}{key}"))
                        .await
                        .map_err(laravel::Error::from)?;

                Ok(value
                    .and_then(|value| decode_redis(&value))
                    .map(|value| Raw { value }))
            }
            #[cfg(feature = "database")]
            Backend::Database { prefix, .. } => {
                use laravel::db::col;

                let row: Option<(String, i64)> = self
                    .table()
                    .select(["value", "expiration"])
                    .filter(col("key").eq(format!("{prefix}{key}")))
                    .first()
                    .await?;

                // DatabaseStore::many(): a row whose expiration has passed counts as missing...
                Ok(row
                    .filter(|(_, expiration)| *expiration > unix_now())
                    .and_then(|(value, _)| self.decode_database(&value))
                    .map(|value| Raw { value }))
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("stores are built only for enabled features"),
        }
    }

    #[cfg(feature = "database")]
    fn table(&self) -> laravel::db::Builder {
        let Backend::Database {
            connection, table, ..
        } = &self.backend
        else {
            unreachable!("only the database store has a table");
        };

        let query = laravel::db::table(table.clone());
        match connection {
            Some(connection) => query.connection(connection.clone()),
            None => query,
        }
    }

    /// The `key` and `value` columns for a value.
    #[cfg_attr(not(feature = "database"), allow(dead_code))]
    fn database_row(&self, key: &str, value: &PhpValue) -> (String, String) {
        let Backend::Database { prefix, base64, .. } = &self.backend else {
            unreachable!("only the database store has rows");
        };

        (format!("{prefix}{key}"), encode_database(value, *base64))
    }

    #[cfg_attr(not(feature = "database"), allow(dead_code))]
    fn decode_database(&self, stored: &str) -> Option<PhpValue> {
        let Backend::Database { base64, .. } = &self.backend else {
            unreachable!("only the database store has rows");
        };

        decode_database(stored, *base64)
    }
}

struct Raw {
    value: PhpValue,
}

/// Another process kept changing a database counter while Rust tried to increment it.
#[derive(Debug, thiserror::Error)]
#[error("the PHP cache counter `{0}` kept changing while Rust incremented it")]
pub struct Contended(String);

/// `RedisStore::serialize()`: finite numbers as they are, anything else through `serialize()`.
pub fn redis_value(value: &PhpValue) -> Vec<u8> {
    match value {
        PhpValue::Int(number) => number.to_string().into_bytes(),
        PhpValue::Float(number) if number.is_finite() => {
            // (string) $float formats like serialize()'s d: value...
            let serialized = php_serde::serialize(value);
            serialized[2..serialized.len() - 1].to_vec()
        }
        _ => php_serde::serialize(value),
    }
}

/// `RedisStore::unserialize()`: numeric strings are returned as they are, which this turns into
/// numbers; anything else is PHP-serialized.
pub fn decode_redis(stored: &[u8]) -> Option<PhpValue> {
    if let Some(number) = php_numeric(stored) {
        return Some(number);
    }

    php_serde::unserialize(stored).ok()
}

/// `DatabaseStore::serialize()`.
pub fn encode_database(value: &PhpValue, base64: bool) -> String {
    use base64::Engine;

    let serialized = php_serde::serialize(value);
    if base64 && serialized.contains(&0) {
        return base64::engine::general_purpose::STANDARD.encode(serialized);
    }

    // serialize() of valid values is text, except for binary strings, which the database stores
    // byte for byte on MySQL. A Rust String can't hold those, so they're stored lossily...
    String::from_utf8(serialized)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

/// `DatabaseStore::unserialize()`: on SQLite and PostgreSQL, a value without `:` or `;` is
/// base64.
pub fn decode_database(stored: &str, base64: bool) -> Option<PhpValue> {
    use base64::Engine;

    if base64 && !stored.contains([':', ';']) {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(stored.trim())
            .ok()?;
        return php_serde::unserialize(&decoded).ok();
    }

    php_serde::unserialize(stored.as_bytes()).ok()
}

/// PHP's `is_numeric()` for a stored string, as a number: an integer when it has no fraction or
/// exponent and fits, else a float.
fn php_numeric(bytes: &[u8]) -> Option<PhpValue> {
    let text = std::str::from_utf8(bytes).ok()?;
    // is_numeric() allows leading and, since PHP 8, trailing whitespace...
    let trimmed = text.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    if digits.is_empty() || !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }

    if digits.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(number) = trimmed.parse::<i64>()
    {
        return Some(PhpValue::Int(number));
    }

    let valid = {
        let (mantissa, exponent) = match digits.find(['e', 'E']) {
            Some(at) => (&digits[..at], Some(&digits[at + 1..])),
            None => (digits, None),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let mantissa_ok = (!whole.is_empty() || !fraction.is_empty())
            && whole.bytes().all(|b| b.is_ascii_digit())
            && fraction.bytes().all(|b| b.is_ascii_digit());
        let exponent_ok = exponent.is_none_or(|exponent| {
            let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            !exponent.is_empty() && exponent.bytes().all(|b| b.is_ascii_digit())
        });
        mantissa_ok && exponent_ok
    };

    valid
        .then(|| trimmed.parse::<f64>().ok())
        .flatten()
        .map(PhpValue::Float)
}

#[cfg(feature = "database")]
/// `(int) $value` for the values a counter can hold, or `None` when PHP wouldn't treat it as
/// numeric (`DatabaseStore::incrementOrDecrement()` checks `is_numeric()`).
fn php_int_of(value: &PhpValue) -> Option<i64> {
    match value {
        PhpValue::Int(number) => Some(*number),
        #[allow(clippy::cast_possible_truncation)]
        PhpValue::Float(number) if number.is_finite() => Some(*number as i64),
        PhpValue::String(bytes) => match php_numeric(bytes)? {
            PhpValue::Int(number) => Some(number),
            #[allow(clippy::cast_possible_truncation)]
            PhpValue::Float(number) => Some(number as i64),
            _ => None,
        },
        _ => None,
    }
}

/// A Rust value as PHP stores it, through JSON like the rest of Oxidize.
pub(crate) fn to_php<T: Serialize + ?Sized>(value: &T) -> laravel::Result<PhpValue> {
    let json = serde_json::to_value(value).map_err(laravel::Error::from)?;
    PhpValue::from_json(&json).map_err(laravel::Error::from)
}

/// A PHP value as a Rust type, through JSON.
pub(crate) fn from_php<T: DeserializeOwned>(value: &PhpValue) -> laravel::Result<T> {
    let json = value.to_json().map_err(laravel::Error::from)?;
    serde_json::from_value(json).map_err(laravel::Error::from)
}

#[cfg(feature = "database")]
/// `DatabaseStore`'s `expiration` column: now plus the TTL in seconds.
fn expiration(ttl: Duration) -> i64 {
    unix_now().saturating_add(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX))
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_numbers_like_is_numeric() {
        assert_eq!(php_numeric(b"42"), Some(PhpValue::Int(42)));
        assert_eq!(php_numeric(b"-7"), Some(PhpValue::Int(-7)));
        assert_eq!(php_numeric(b"1.5"), Some(PhpValue::Float(1.5)));
        assert_eq!(php_numeric(b"1.0E+25"), Some(PhpValue::Float(1.0e25)));
        assert_eq!(php_numeric(b".5"), Some(PhpValue::Float(0.5)));
        assert_eq!(php_numeric(b" 12 "), Some(PhpValue::Int(12)));
        assert_eq!(php_numeric(b"i:42;"), None);
        assert_eq!(php_numeric(b"0x1A"), None);
        assert_eq!(php_numeric(b"1e"), None);
        assert_eq!(php_numeric(b"."), None);
        assert_eq!(php_numeric(b""), None);
        assert_eq!(php_numeric(b"-"), None);
    }
}
