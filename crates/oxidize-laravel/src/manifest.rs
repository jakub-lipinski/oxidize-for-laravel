//! The PHP app's resolved configuration, written by `php artisan oxidize:manifest` to
//! `rust/oxidize.json`.
//!
//! The manifest holds what PHP's `config()` returns, so cached config, config files and `env()`
//! defaults all count, and the Rust app no longer needs `OXIDIZE_*` copies of the PHP settings.
//! It never holds secrets: Rust reads `APP_KEY`, `APP_PREVIOUS_KEYS`, `DB_PASSWORD` and
//! `REDIS_PASSWORD` from the same environment variables the PHP app uses.
//!
//! Oxidize looks for the manifest at `OXIDIZE_MANIFEST`, then at `oxidize.json` in the
//! application's base path (`APP_BASE_PATH`, default the working directory). The PHP side is
//! `php/src/Manifest.php` in this repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The manifest format this version reads.
pub const FORMAT: u32 = 1;

/// The manifest file name inside the Rust app.
pub const FILE_NAME: &str = "oxidize.json";

/// `rust/oxidize.json`, as `php artisan oxidize:manifest` writes it.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Manifest {
    pub format: u32,
    /// The PHP package's version.
    pub oxidize: String,
    /// The PHP app's Laravel version.
    pub laravel: String,
    pub app: App,
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    pub session: Session,
    pub redis: Redis,
    pub cache: Cache,
    pub database: Database,
    pub auth: Auth,
    #[serde(default)]
    pub sanctum: Option<Sanctum>,
    pub queue: Queue,
    /// Where `laravel/ai` stores conversations, when the PHP app has it.
    #[serde(default)]
    pub ai: Option<Ai>,
    /// `sha256:` and the hash of the rest, which `oxidize:doctor` compares with a fresh build.
    pub hash: String,
    /// Where the manifest was read from.
    #[serde(skip)]
    pub path: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct App {
    pub name: String,
    #[serde(default)]
    pub env: String,
    #[serde(default)]
    pub url: String,
    pub cipher: String,
    /// `config('app.timezone')`, in which Eloquent stores timestamps. Manifests written before
    /// 0.3 don't have it, and Laravel's default is `UTC`.
    #[serde(default = "utc")]
    pub timezone: String,
}

fn utc() -> String {
    "UTC".to_owned()
}

/// `config('session')`, resolved.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Session {
    pub driver: String,
    pub lifetime: i64,
    #[serde(default)]
    pub expire_on_close: bool,
    #[serde(default)]
    pub encrypt: bool,
    pub serialization: String,
    #[serde(default)]
    pub files: Option<PathBuf>,
    #[serde(default)]
    pub connection: Option<String>,
    pub table: String,
    #[serde(default)]
    pub store: Option<String>,
    /// The key prefix of the cache store behind a cache-based driver, such as `redis`.
    #[serde(default)]
    pub cache_prefix: Option<String>,
    pub cookie: String,
    pub path: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub secure: bool,
    pub http_only: bool,
    #[serde(default)]
    pub same_site: Option<String>,
    #[serde(default)]
    pub partitioned: bool,
}

/// `config('database.redis')`, without passwords.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Redis {
    #[serde(default)]
    pub client: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub connections: BTreeMap<String, RedisConnection>,
}

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct RedisConnection {
    /// The URL with its password removed.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub scheme: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub database: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Cache {
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub prefix: String,
    /// `config('cache.limiter')`: the store `RateLimiter` uses, when it isn't the default.
    #[serde(default)]
    pub limiter: Option<String>,
    /// The `database` and `redis` stores of `config('cache.stores')`.
    #[serde(default)]
    pub stores: BTreeMap<String, CacheStore>,
}

/// A cache store the Rust app can read.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct CacheStore {
    /// `database` or `redis`.
    pub driver: String,
    /// The database connection, or the Redis connection (`cache` in a new app).
    #[serde(default)]
    pub connection: Option<String>,
    /// The database store's table.
    #[serde(default)]
    pub table: Option<String>,
    /// The store's own prefix, which wins over `cache.prefix`.
    #[serde(default)]
    pub prefix: Option<String>,
    /// The connection `Cache::lock()` uses: `lock_connection`, or else the store's connection
    /// (`CacheManager::createRedisDriver`, `createDatabaseDriver`). A new app's redis store
    /// locks on `default` while its values live on `cache`.
    #[serde(default)]
    pub lock_connection: Option<String>,
    /// The database store's lock table (`cache_locks` in a new app).
    #[serde(default)]
    pub lock_table: Option<String>,
    /// The database store's `lock_timeout`: how long a lock taken without a duration lasts.
    #[serde(default)]
    pub lock_timeout: Option<u64>,
}

impl CacheStore {
    /// The Redis connection the store's locks use, or `None` in a manifest written before
    /// Oxidize knew about locks. Guessing would be wrong for a new app, whose redis store locks on
    /// `default` while its values live on `cache`.
    pub fn redis_lock_connection(&self) -> Option<&str> {
        self.lock_connection.as_deref()
    }
}

/// The PHP app's default database connection, and the ones its sessions and queue use.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Database {
    pub default: String,
    #[serde(default)]
    pub connections: BTreeMap<String, DatabaseConnection>,
}

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct DatabaseConnection {
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub prefix: String,
}

/// The default guard and the table of its users.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Auth {
    pub guard: String,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub table: Option<String>,
    /// `config('auth.password_timeout')` in seconds. Manifests written before 0.8 don't have it.
    #[serde(default)]
    pub password_timeout: Option<i64>,
}

/// `config('sanctum')` when Sanctum is installed.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Sanctum {
    #[serde(default)]
    pub stateful: Vec<String>,
    #[serde(default)]
    pub guard: Vec<String>,
    #[serde(default)]
    pub expiration: Option<i64>,
    #[serde(default)]
    pub token_prefix: String,
    /// The morph class personal access tokens name in `tokenable_type`, such as
    /// `App\Models\User`.
    #[serde(default)]
    pub tokenable_type: Option<String>,
}

/// `config('ai.conversations')` when laravel/ai is installed.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Ai {
    #[serde(default)]
    pub connection: Option<String>,
    pub conversations_table: String,
    pub messages_table: String,
    /// The morph class of the default guard's users, in `participant_type`.
    #[serde(default)]
    pub participant_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Queue {
    pub default: String,
    #[serde(default)]
    pub connections: BTreeMap<String, QueueConnection>,
    #[serde(default)]
    pub failed_table: Option<String>,
    /// `config('oxidize.rust_queue')`: where PHP stores messages for Rust.
    #[serde(default)]
    pub rust: Option<RustQueue>,
    /// Laravel Horizon's settings, when the PHP app runs it.
    #[serde(default)]
    pub horizon: Option<Horizon>,
}

/// `config('horizon')`: where Horizon keeps the jobs its dashboard lists.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct Horizon {
    /// `horizon.prefix`, which replaces the Redis prefix on Horizon's connection.
    pub prefix: String,
    /// `horizon.use`: the PHP Redis connection Horizon's keys live on.
    pub connection: String,
    /// `horizon.trim.pending`: minutes a pending job's hash is kept.
    pub trim_pending: u64,
    /// Whether `horizon.silenced` lists `HandleRustMessage`.
    #[serde(default)]
    pub silenced: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct QueueConnection {
    pub driver: String,
    #[serde(default)]
    pub connection: Option<String>,
    #[serde(default)]
    pub table: Option<String>,
    #[serde(default)]
    pub queue: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct RustQueue {
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub connection: Option<String>,
    #[serde(default)]
    pub table: Option<String>,
    #[serde(default)]
    pub queue: Option<String>,
}

/// The manifest can't be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ManifestError {
    #[error("could not read the Oxidize manifest at {path}: {reason}")]
    Unreadable { path: PathBuf, reason: String },
    #[error(
        "the Oxidize manifest at {path} isn't valid ({reason}); regenerate it with `php artisan oxidize:manifest`"
    )]
    Invalid { path: PathBuf, reason: String },
    #[error(
        "the Oxidize manifest at {path} has format {found}, but this oxidize-laravel reads format {FORMAT}; update the PHP and Rust packages to the same version"
    )]
    Format { path: PathBuf, found: u32 },
}

impl Manifest {
    /// Finds and reads the manifest through a variable lookup: `OXIDIZE_MANIFEST`, then
    /// `oxidize.json` in `APP_BASE_PATH` or the working directory. `Ok(None)` when there is none.
    pub fn locate(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Option<Self>, ManifestError> {
        if let Some(path) = lookup("OXIDIZE_MANIFEST").filter(|path| !path.is_empty()) {
            return Self::read(Path::new(&path)).map(Some);
        }

        let base = lookup("APP_BASE_PATH").unwrap_or_else(|| ".".to_owned());
        let path = Path::new(&base).join(FILE_NAME);
        if !path.is_file() {
            return Ok(None);
        }

        Self::read(&path).map(Some)
    }

    /// Reads the manifest at `path`.
    pub fn read(path: &Path) -> Result<Self, ManifestError> {
        let json = std::fs::read(path).map_err(|error| ManifestError::Unreadable {
            path: path.to_owned(),
            reason: error.to_string(),
        })?;

        Self::parse(&json, path)
    }

    /// Parses a manifest's JSON. `path` is only used in errors and kept in [`Manifest::path`].
    pub fn parse(json: &[u8], path: &Path) -> Result<Self, ManifestError> {
        // Check the format before the fields, so a newer layout reports the version mismatch...
        let format = serde_json::from_slice::<serde_json::Value>(json)
            .map_err(|error| ManifestError::Invalid {
                path: path.to_owned(),
                reason: error.to_string(),
            })?
            .get("format")
            .and_then(serde_json::Value::as_u64);
        match format {
            Some(format) if format == u64::from(FORMAT) => {}
            Some(found) => {
                return Err(ManifestError::Format {
                    path: path.to_owned(),
                    found: u32::try_from(found).unwrap_or(u32::MAX),
                });
            }
            None => {
                return Err(ManifestError::Invalid {
                    path: path.to_owned(),
                    reason: "no format number".to_owned(),
                });
            }
        }

        let mut manifest: Self =
            serde_json::from_slice(json).map_err(|error| ManifestError::Invalid {
                path: path.to_owned(),
                reason: error.to_string(),
            })?;
        manifest.path = path.to_owned();

        Ok(manifest)
    }

    /// The environment variable holding a secret, such as `app_key`, by its manifest name.
    pub fn secret_variable<'a>(&'a self, secret: &'a str, default: &'a str) -> &'a str {
        self.secrets.get(secret).map_or(default, String::as_str)
    }
}
