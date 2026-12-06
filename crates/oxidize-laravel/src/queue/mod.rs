//! A message bridge between the PHP app's queue and the Rust app's queue.
//!
//! Messages travel in a neutral, versioned envelope:
//!
//! ```json
//! {"v":1,"id":"0199f3c2-…","name":"orders.confirmation","payload":{…},"attempts":0,"created_at":1796150828}
//! ```
//!
//! **Rust → PHP.** [`to_php`] queues a genuine Laravel PHP job, `Oxidize\Jobs\HandleRustMessage`,
//! on the PHP app's `database` or `redis` queue (`OXIDIZE_PHP_QUEUE_CONNECTION`). Its worker
//! (`php artisan queue:work`, Horizon) runs it with no extra setup, and the handler registered
//! with `Oxidize::handle('orders.confirmation', SendOrderConfirmation::class)` gets the payload.
//!
//! ```ignore
//! oxidize_laravel::to_php("orders.confirmation", json!({ "order_id": 1001 }))
//!     .on_queue("default")
//!     .delay(Duration::from_secs(30))
//!     .dispatch()
//!     .await?;
//! ```
//!
//! **PHP → Rust.** `Oxidize::toRust('search.reindex', [...])` stores the envelope in the
//! `oxidize_messages` table or the `oxidize:messages:{queue}` Redis list. The provider adds an
//! `oxidize` queue connection whose driver reads them, and [`from_php`] maps each name to an
//! ordinary Rust job, so `laravel queue:work oxidize` runs it with the job's own `tries`,
//! `backoff`, `timeout` and failed-job handling:
//!
//! ```ignore
//! providers.add(oxidize_laravel::from_php::<ReindexProducts>("search.reindex"));
//! ```
//!
//! # Why the two apps never share a jobs or failed_jobs table
//!
//! - **The payloads aren't each other's.** A PHP worker unserializes `data.command` into a PHP
//!   class and calls `CallQueuedHandler@call`; a Rust worker looks up a Rust job by `job` and reads
//!   `data` as JSON. Each worker would claim the other's jobs and fail them, or worse, retry them.
//! - **The tables aren't the same shape.** Laravel for Rust's `jobs` table keeps `reserved_at`,
//!   `available_at` and `created_at` as timestamps where PHP keeps Unix integers, and its
//!   `failed_jobs` has `job_id` and `error` where PHP's has `uuid` and `exception`. Rows written
//!   by one break the other's queries, and `queue:retry` on either side would push a job its own
//!   workers can't run.
//! - **The migrations collide.** Both frameworks name the migration `create_jobs_table` and record
//!   it in the same `migrations` table, so on a shared database only one schema ever gets created.
//!
//! So the PHP app keeps its `jobs` and `failed_jobs`. Messages for Rust go to
//! `oxidize_messages` (or a Redis list), and the Rust app's failed jobs to
//! `oxidize_failed_jobs`: set `DB_QUEUE_FAILED_TABLE=oxidize_failed_jobs` in the Rust app. The PHP
//! package's migration creates both tables, since the PHP app owns the shared schema.

#[cfg(any(feature = "database", feature = "redis"))]
pub mod driver;
pub mod php;
pub mod php_job;

pub use php_job::{PhpArg, PhpJob};
/// For the parameters of generated [`PhpJob`] builders.
pub use serde::Serialize;
/// For the nullable array parameters of generated [`PhpJob`] builders.
pub use serde_json::Value as JsonValue;

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{LazyLock, RwLock};
use std::time::Duration;

use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::queue::Job;
use serde::Deserialize;
use serde_json::Value;

use crate::env::Vars;
use crate::php_serde::{PhpKey, PhpValue};
use crate::session::{ConfigError, PhpRedisConfig, PhpSessionConfig};

/// The envelope format this version reads and writes.
pub const VERSION: u32 = 1;

/// The Rust queue connection the provider adds for messages from PHP.
pub const CONNECTION: &str = "oxidize";

/// The Redis connection Oxidize registers for the PHP app's queue.
#[cfg(feature = "redis")]
pub(crate) const PHP_QUEUE_REDIS: &str = "oxidize.php-queue";
/// The Rust Redis connection for Horizon's keys (`horizon.use`).
#[cfg(feature = "redis")]
pub(crate) const HORIZON_REDIS: &str = "oxidize.horizon";

/// The Redis connection Oxidize registers for messages from PHP.
#[cfg(feature = "redis")]
pub(crate) const RUST_QUEUE_REDIS: &str = "oxidize.rust-queue";

/// A message between the two apps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u32,
    pub id: String,
    pub name: String,
    pub payload: Value,
    pub attempts: u32,
    pub created_at: i64,
}

impl Envelope {
    pub fn new(name: impl Into<String>, payload: Value, now: i64) -> Self {
        Self {
            v: VERSION,
            id: uuid_v4(),
            name: name.into(),
            payload,
            attempts: 0,
            created_at: now,
        }
    }

    /// The envelope as the PHP array `HandleRustMessage::$message` holds.
    pub fn to_php(&self) -> PhpValue {
        let entry = |key: &str, value: PhpValue| (PhpKey::String(key.as_bytes().to_vec()), value);
        let payload = PhpValue::from_json(&self.payload).unwrap_or(PhpValue::Array(Vec::new()));

        PhpValue::Array(vec![
            entry("v", PhpValue::Int(i64::from(self.v))),
            entry("id", PhpValue::String(self.id.as_bytes().to_vec())),
            entry("name", PhpValue::String(self.name.as_bytes().to_vec())),
            entry("payload", payload),
            entry("attempts", PhpValue::Int(i64::from(self.attempts))),
            entry("created_at", PhpValue::Int(self.created_at)),
        ])
    }
}

/// Where messages travel, from the same variables as the PHP app's `config/queue.php` and the
/// Oxidize PHP package's `config/oxidize.php`, each with an `OXIDIZE_` override.
#[derive(Debug, Clone)]
pub struct PhpQueueConfig {
    /// `OXIDIZE_PHP_QUEUE_CONNECTION`, default `database`: the PHP queue connection [`to_php`]
    /// pushes to, `database` or `redis`.
    pub php_connection: String,
    /// `DB_QUEUE_CONNECTION`: the Rust database connection holding the PHP `jobs` table.
    pub php_database_connection: Option<String>,
    /// `DB_QUEUE_TABLE`, default `jobs`.
    pub php_database_table: String,
    /// `DB_QUEUE`, default `default`.
    pub php_database_queue: String,
    /// `REDIS_QUEUE_CONNECTION`, default `default`: the PHP Redis connection of the queue.
    pub php_redis_connection: String,
    /// `REDIS_QUEUE`, default `default`.
    pub php_redis_queue: String,
    /// `OXIDIZE_RUST_QUEUE_DRIVER`, default `database`: where PHP stores messages for Rust.
    pub rust_driver: String,
    /// `OXIDIZE_RUST_QUEUE_CONNECTION`: the database connection, or the PHP Redis connection name.
    pub rust_connection: Option<String>,
    /// `OXIDIZE_RUST_QUEUE_TABLE`, default `oxidize_messages`.
    pub rust_table: String,
    /// `OXIDIZE_RUST_QUEUE`, default `default`.
    pub rust_queue: String,
    pub redis: PhpRedisConfig,
    /// Laravel Horizon, when the PHP app runs it: [`to_php`] on the redis queue then writes
    /// what Horizon's own push writes, so its dashboard lists the job. From the manifest, or
    /// `OXIDIZE_HORIZON_PREFIX` (empty turns it off) and `OXIDIZE_HORIZON_CONNECTION`.
    pub horizon: Option<HorizonConfig>,
    /// `config('database.default')`, or `OXIDIZE_DB_CONNECTION` (default `sqlite`) without a
    /// manifest: the connection a model in a [`PhpJob`] records unless its class names one.
    pub php_database_default: String,
    sessions: PhpSessionConfig,
}

/// Where Horizon keeps the jobs its dashboard lists (`config/horizon.php`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HorizonConfig {
    /// `horizon.prefix`, which replaces the Redis prefix on Horizon's connection.
    pub prefix: String,
    /// `horizon.use`, default `default`: the PHP Redis connection of Horizon's keys.
    pub connection: String,
    /// `horizon.trim.pending`, default 60: minutes a pending job's hash is kept.
    pub trim_pending: u64,
    /// Whether `horizon.silenced` lists `HandleRustMessage`.
    pub silenced: bool,
}

impl HorizonConfig {
    /// `OXIDIZE_HORIZON_PREFIX` and `OXIDIZE_HORIZON_CONNECTION` over the manifest's settings.
    fn resolve(manifest: Option<HorizonConfig>, vars: &Vars<'_>) -> Option<Self> {
        let horizon = match vars.oxidize_only("HORIZON_PREFIX") {
            Some(prefix) if prefix.is_empty() => return None,
            Some(prefix) => Self {
                prefix,
                ..manifest.unwrap_or_else(|| Self {
                    prefix: String::new(),
                    connection: "default".to_owned(),
                    trim_pending: 60,
                    silenced: false,
                })
            },
            None => manifest?,
        };

        Some(match vars.oxidize_only("HORIZON_CONNECTION") {
            Some(connection) => Self {
                connection,
                ..horizon
            },
            None => horizon,
        })
    }
}

impl PhpQueueConfig {
    pub fn from_env(env: &Env) -> Self {
        Self::from_lookup(|name| env.get::<String>(name))
    }

    /// Reads the configuration from the manifest when there is one, or else from the environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        match crate::manifest::Manifest::locate(&lookup) {
            Ok(Some(manifest)) => Self::from_manifest(&manifest, lookup),
            // PhpSessions reports a broken manifest at boot...
            _ => Self::from_environment(lookup),
        }
    }

    /// The PHP app's queue settings from the manifest. `OXIDIZE_*` variables still win.
    pub fn from_manifest(
        manifest: &crate::manifest::Manifest,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let vars = Vars(&lookup);
        let sessions = PhpSessionConfig::from_manifest(manifest, &lookup);
        let queue = &manifest.queue;
        let database = queue.connections.get("database");
        let redis = queue.connections.get("redis");
        let rust = queue.rust.as_ref();
        let setting = |name: &str, value: Option<&String>, default: &str| {
            vars.oxidize_only(name)
                .or_else(|| value.cloned())
                .unwrap_or_else(|| default.to_owned())
        };

        // The PHP default connection when it's one Oxidize can write to, as in config/queue.php...
        let php_default = queue
            .connections
            .get(&queue.default)
            .map(|connection| connection.driver.as_str());

        Self {
            php_connection: vars
                .oxidize_only("PHP_QUEUE_CONNECTION")
                .unwrap_or_else(|| {
                    match php_default {
                        Some("redis") => "redis",
                        _ => "database",
                    }
                    .to_owned()
                }),
            php_database_connection: vars
                .oxidize_only("DB_QUEUE_CONNECTION")
                .or_else(|| database.and_then(|database| database.connection.clone()))
                .filter(|value| !value.is_empty()),
            php_database_table: setting(
                "DB_QUEUE_TABLE",
                database.and_then(|d| d.table.as_ref()),
                "jobs",
            ),
            php_database_queue: setting(
                "DB_QUEUE",
                database.and_then(|d| d.queue.as_ref()),
                "default",
            ),
            php_redis_connection: setting(
                "REDIS_QUEUE_CONNECTION",
                redis.and_then(|r| r.connection.as_ref()),
                "default",
            ),
            php_redis_queue: setting(
                "REDIS_QUEUE",
                redis.and_then(|r| r.queue.as_ref()),
                "default",
            ),
            rust_driver: setting(
                "RUST_QUEUE_DRIVER",
                rust.and_then(|r| r.driver.as_ref()),
                "database",
            ),
            rust_connection: vars
                .oxidize_only("RUST_QUEUE_CONNECTION")
                .or_else(|| rust.and_then(|r| r.connection.clone()))
                .filter(|value| !value.is_empty()),
            rust_table: setting(
                "RUST_QUEUE_TABLE",
                rust.and_then(|r| r.table.as_ref()),
                "oxidize_messages",
            ),
            rust_queue: setting("RUST_QUEUE", rust.and_then(|r| r.queue.as_ref()), "default"),
            redis: sessions.redis.clone(),
            horizon: HorizonConfig::resolve(
                queue.horizon.as_ref().map(|horizon| HorizonConfig {
                    prefix: horizon.prefix.clone(),
                    connection: horizon.connection.clone(),
                    trim_pending: horizon.trim_pending,
                    silenced: horizon.silenced,
                }),
                &vars,
            ),
            php_database_default: manifest.database.default.clone(),
            sessions,
        }
    }

    /// Oxidize 0.1's configuration from environment variables. Deprecated.
    pub fn from_environment(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let vars = Vars(&lookup);
        let optional = |name| vars.get(name).filter(|value: &String| !value.is_empty());
        let text = |name, default: &str| vars.get(name).unwrap_or_else(|| default.to_owned());
        let sessions = PhpSessionConfig::from_environment(&lookup);

        Self {
            php_connection: vars
                .oxidize_only("PHP_QUEUE_CONNECTION")
                .unwrap_or_else(|| "database".to_owned()),
            php_database_connection: optional("DB_QUEUE_CONNECTION"),
            php_database_table: text("DB_QUEUE_TABLE", "jobs"),
            php_database_queue: text("DB_QUEUE", "default"),
            php_redis_connection: text("REDIS_QUEUE_CONNECTION", "default"),
            php_redis_queue: text("REDIS_QUEUE", "default"),
            rust_driver: vars
                .oxidize_only("RUST_QUEUE_DRIVER")
                .unwrap_or_else(|| "database".to_owned()),
            rust_connection: vars
                .oxidize_only("RUST_QUEUE_CONNECTION")
                .filter(|value| !value.is_empty()),
            rust_table: vars
                .oxidize_only("RUST_QUEUE_TABLE")
                .unwrap_or_else(|| "oxidize_messages".to_owned()),
            rust_queue: vars
                .oxidize_only("RUST_QUEUE")
                .unwrap_or_else(|| "default".to_owned()),
            redis: sessions.redis.clone(),
            horizon: HorizonConfig::resolve(None, &vars),
            php_database_default: optional("DB_CONNECTION").unwrap_or_else(|| "sqlite".to_owned()),
            sessions,
        }
    }

    /// The PHP queue's default queue name.
    pub fn php_queue(&self) -> &str {
        if self.php_connection == "redis" {
            &self.php_redis_queue
        } else {
            &self.php_database_queue
        }
    }

    /// The phpredis key prefix (`REDIS_PREFIX`), which PHP adds to every queue key.
    pub fn redis_prefix(&self) -> Result<String, ConfigError> {
        self.sessions.redis_prefix()
    }
}

/// A message for the PHP app, sent with [`dispatch`](Self::dispatch).
#[must_use = "a message is only sent when dispatched"]
pub struct PendingPhpMessage {
    name: String,
    payload: Result<Value, serde_json::Error>,
    queue: Option<String>,
    delay: Option<Duration>,
    tries: Option<u32>,
    backoff: Option<Vec<u64>>,
}

/// Starts a message for the PHP app, run by the handler registered there with
/// `Oxidize::handle($name, Handler::class)`.
pub fn to_php(name: impl Into<String>, payload: impl Serialize) -> PendingPhpMessage {
    PendingPhpMessage {
        name: name.into(),
        payload: serde_json::to_value(payload),
        queue: None,
        delay: None,
        tries: None,
        backoff: None,
    }
}

impl PendingPhpMessage {
    /// The PHP queue to push to, instead of the connection's default.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// Makes the job available after `delay`, in whole seconds.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// How many times PHP may attempt the job (`$tries`). Without it, the PHP worker's `--tries`.
    pub fn tries(mut self, tries: u32) -> Self {
        self.tries = Some(tries);
        self
    }

    /// The waits between attempts (`$backoff`), in whole seconds.
    pub fn backoff(mut self, waits: impl IntoIterator<Item = Duration>) -> Self {
        self.backoff = Some(waits.into_iter().map(|wait| wait.as_secs()).collect());
        self
    }

    /// Pushes the job onto the PHP queue and returns the message's ID.
    pub async fn dispatch(self) -> laravel::Result<String> {
        let config = laravel::resolve::<PhpQueue>().await?;
        let payload = self
            .payload
            .map_err(|_| laravel::Error::msg("the message payload isn't JSON"))?;
        if !payload.is_object() {
            return Err(laravel::Error::msg(
                "a message payload must be a JSON object",
            ));
        }

        let message = Envelope::new(self.name, payload, crate::session::unix_now());
        let options = php::PhpJobOptions {
            connection: config.0.php_connection.clone(),
            queue: self
                .queue
                .unwrap_or_else(|| config.0.php_queue().to_owned()),
            tries: self.tries,
            backoff: self.backoff,
            delay: self.delay.filter(|delay| delay.as_secs() > 0),
        };

        php::push(&config.0, &message, &options).await?;

        Ok(message.id)
    }
}

/// The PHP queue [`to_php`] pushes to. Registered by [`crate::OxidizeServiceProvider`].
pub struct PhpQueue(pub(crate) PhpQueueConfig);

/// Messages from PHP that the Rust app runs, as message name → Rust job name.
static ROUTES: LazyLock<RwLock<HashMap<String, &'static str>>> = LazyLock::new(Default::default);

/// Runs messages named `name` from the PHP app as the Rust job `T`. The message's payload is
/// the job's fields, so `T` deserializes from it like any queued job. Add the result as a
/// provider:
///
/// ```ignore
/// providers.add(oxidize_laravel::from_php::<ReindexProducts>("search.reindex"));
/// ```
pub fn from_php<T: Job>(name: impl Into<String>) -> FromPhp<T> {
    FromPhp {
        name: name.into(),
        _job: PhantomData,
    }
}

/// A route for messages from PHP, from [`from_php`].
pub struct FromPhp<T> {
    name: String,
    _job: PhantomData<fn() -> T>,
}

impl<T: Job> ServiceProvider for FromPhp<T> {
    fn register(&self, _: &mut Registrar) {
        let mut routes = ROUTES
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(existing) = routes
            .get(&self.name)
            .filter(|existing| **existing != T::NAME)
        {
            panic!(
                "the PHP message `{}` is routed to both `{existing}` and `{}`; route each name to one job",
                self.name,
                T::NAME
            );
        }
        routes.insert(self.name.clone(), T::NAME);
    }
}

/// The Rust job a message name runs, if one is routed.
#[cfg(any(feature = "database", feature = "redis"))]
pub(crate) fn job_for(name: &str) -> Option<&'static str> {
    ROUTES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(name)
        .copied()
}

/// The message name routed to a Rust job, for jobs pushed back by `queue:retry`.
#[cfg(any(feature = "database", feature = "redis"))]
pub(crate) fn name_for(job: &str) -> Option<String> {
    ROUTES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(_, routed)| **routed == job)
        .map(|(name, _)| name.clone())
}

/// Adds the configuration and services; called by [`crate::OxidizeServiceProvider`].
pub(crate) fn configure(config: &mut Config, env: &Env) {
    let queue = PhpQueueConfig::from_env(env);

    // Without a database or Redis feature there's nowhere to read messages from PHP...
    #[cfg(any(feature = "database", feature = "redis"))]
    config.queue.add_connection(
        CONNECTION,
        laravel::config::queue::ConnectionConfig::custom(driver::DRIVER)
            .queue(queue.rust_queue.clone()),
    );
    config.set(queue);
}

pub(crate) fn register(app: &mut Registrar) {
    app.singleton(async |app| {
        let config = app.config().section::<PhpQueueConfig>().clone();

        #[cfg(feature = "redis")]
        if config.php_connection == "redis" {
            let (url, database) = config.redis.connection(&config.php_redis_connection)?;
            app.resolve::<laravel::redis::RedisManager>()
                .await?
                .add_connection(
                    PHP_QUEUE_REDIS,
                    laravel::config::redis::ConnectionConfig::new(url).database(database),
                );

            if let Some(horizon) = &config.horizon {
                let (url, database) = config.redis.connection(&horizon.connection)?;
                app.resolve::<laravel::redis::RedisManager>()
                    .await?
                    .add_connection(
                        HORIZON_REDIS,
                        laravel::config::redis::ConnectionConfig::new(url).database(database),
                    );
            }
        }

        Ok(PhpQueue(config))
    });

    #[cfg(any(feature = "database", feature = "redis"))]
    app.queue().extend(driver::DRIVER, async |app, _| {
        driver::OxidizeDriver::new(&app).await
    });
}

/// A random version 4 UUID, as `Str::uuid()` makes.
pub(crate) fn uuid_v4() -> String {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).expect("the operating system provides random bytes");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// A random alphanumeric string, as `Str::random()` makes.
pub(crate) fn random_string(length: usize) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

    let mut bytes = vec![0_u8; length];
    getrandom::fill(&mut bytes).expect("the operating system provides random bytes");

    bytes
        .iter()
        .map(|byte| ALPHABET[usize::from(*byte) % ALPHABET.len()] as char)
        .collect()
}
