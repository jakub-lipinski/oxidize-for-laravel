//! Reading the PHP app's Laravel sessions from Rust.
//!
//! [`PhpSessions`] finds the session ID in the PHP session cookie, reads the payload from the
//! PHP app's driver, decrypts it when `SESSION_ENCRYPT` is on, and unserializes it, the way
//! `Illuminate\Session\Store::start()` does. Handlers take a [`PhpSession`]. Nothing is
//! written back: PHP stays the owner of its sessions.
//!
//! # Configuration
//!
//! [`PhpSessionConfig`] reads the PHP app's variables with Laravel 13's defaults. **The Rust app
//! has its own session cookie and its own `SESSION_*` settings**, which use the same names. So
//! every variable can also be given with an `OXIDIZE_` prefix, which wins over the plain name.
//! Whenever the two apps differ, set the PHP app's value with the prefix:
//!
//! | Variable | PHP default | Used for |
//! | --- | --- | --- |
//! | `OXIDIZE_APP_KEY` / `APP_KEY` | required | Decrypting the PHP cookies and encrypted sessions |
//! | `OXIDIZE_APP_PREVIOUS_KEYS` / `APP_PREVIOUS_KEYS` | none | Keys from before a rotation |
//! | `OXIDIZE_APP_CIPHER` only | `AES-256-CBC` | PHP has no `APP_CIPHER`; the Rust one is the Rust app's |
//! | `OXIDIZE_APP_NAME` / `APP_NAME` | `laravel` | Deriving the cookie name and Redis prefixes |
//! | `OXIDIZE_SESSION_DRIVER` / `SESSION_DRIVER` | `database` | `database`, `redis`, `file` or `cookie` |
//! | `OXIDIZE_SESSION_COOKIE` / `SESSION_COOKIE` | `Str::slug(APP_NAME).'-session'` | The PHP session cookie |
//! | `OXIDIZE_SESSION_LIFETIME` / `SESSION_LIFETIME` | `120` | Expiry, in minutes |
//! | `OXIDIZE_SESSION_FAIL_CLOSED` / `SESSION_FAIL_CLOSED` | `false` | Return HTTP 503 on a store read failure |
//! | `OXIDIZE_SESSION_ENCRYPT` / `SESSION_ENCRYPT` | `false` | Encrypted session payloads |
//! | `OXIDIZE_SESSION_TABLE` / `SESSION_TABLE` | `sessions` | The database driver's table |
//! | `OXIDIZE_SESSION_CONNECTION` / `SESSION_CONNECTION` | none | The Rust database connection, or the PHP Redis connection (`default` or `cache`) |
//! | `OXIDIZE_SESSION_STORE` / `SESSION_STORE` | none | Only `redis` is supported |
//! | `OXIDIZE_REDIS_URL`, `_SCHEME`, `_HOST`, `_PORT`, `_USERNAME`, `_PASSWORD`, `_DB`, `_CACHE_DB` | `127.0.0.1:6379`, db 0 and 1 | The PHP app's Redis |
//! | `OXIDIZE_REDIS_PREFIX` / `REDIS_PREFIX` | `Str::slug(APP_NAME).'-database-'` | phpredis key prefix |
//! | `OXIDIZE_CACHE_PREFIX` / `CACHE_PREFIX` | `Str::slug(APP_NAME).'-cache-'` | Cache key prefix |
//! | `OXIDIZE_SESSION_FILES` only | none | The PHP app's `storage/framework/sessions`, for the file driver |
//! | `OXIDIZE_SESSION_SERIALIZATION` only | auto-detected | `php` or `json` (`session.serialization`) |
//! | `OXIDIZE_SESSION_PATH`, `_DOMAIN`, `_SECURE_COOKIE`, `_HTTP_ONLY`, `_SAME_SITE`, `_PARTITIONED_COOKIE`, `_EXPIRE_ON_CLOSE` / the same without the prefix | `/`, none, false, true, `lax`, false, false | Cookie attributes for cookie driver writes |
//! | `OXIDIZE_SESSION_WRITES` only | `false` | Let Rust change PHP sessions; see [Writing sessions](#writing-sessions) |
//! | `OXIDIZE_AUTH_GUARD` only | `web` | The PHP guard `PhpAuth` reads |
//! | `OXIDIZE_AUTHENTICATE_SESSION` only | `true` | Reject sessions whose password fingerprint no longer matches, as PHP's `AuthenticateSession` does |
//! | `OXIDIZE_LOGIN_URL` only | none | Where browsers that `Authenticate` turns away are redirected, such as the PHP login page |
//!
//! A typical Rust app sets at least `OXIDIZE_APP_KEY`, `OXIDIZE_APP_NAME`,
//! `OXIDIZE_SESSION_DRIVER` and `OXIDIZE_SESSION_COOKIE`, because its own `APP_KEY`,
//! `APP_NAME`, `SESSION_DRIVER` and `SESSION_COOKIE` describe the Rust app. If `APP_NAME` uses
//! a script other than Latin or Cyrillic, set `OXIDIZE_SESSION_COOKIE` (and the prefixes for
//! Redis) explicitly, since Oxidize won't guess PHP's transliteration.
//!
//! The database driver needs one of the `database-sqlite`, `database-mysql` or
//! `database-postgres` features, and the redis driver the `redis` feature (on by default).
//! The application refuses to boot when the configuration can't work.
//!
//! # Writing sessions
//!
//! Writes are off by default. With `OXIDIZE_SESSION_WRITES=true`, [`PhpSession::put`],
//! [`PhpSession::forget`] and [`PhpSession::flash`] change the session, and Oxidize saves it
//! after the response, in the session's own format (PHP `serialize()` or JSON, encrypted when
//! `SESSION_ENCRYPT` is on).
//!
//! **Read this before turning writes on.** PHP saves the whole session at the end of every
//! request. When a PHP request and a Rust request for the same session overlap, whichever
//! finishes last overwrites the other's changes: a PHP request that started before the Rust
//! write ends by writing back the session it read, without Rust's change, and the other way
//! around. Oxidize narrows the window by reading the stored session again just before writing
//! and replaying only the keys Rust changed, but it can't lock PHP out. Use writes for values
//! where losing a race is harmless, such as `url.intended` or a flash message, never for money,
//! stock or anything a user can't redo.
//!
//! Oxidize only updates sessions that exist (it never creates one), doesn't age flash data,
//! and leaves every key Rust didn't change exactly as it found it.

mod arr;
pub mod config;
pub mod store;

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::digest::Digest;
use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::axum::http::{HeaderValue, header};
use laravel::http::{Next, Request, Response, middleware};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::OnceCell;

pub use config::{
    ConfigError, ConfigSource, CookieAttributes, PhpRedisConfig, PhpSessionConfig, Serialization,
};
pub use store::{
    PhpSessionStore, ReadContext, RequestCookies, StoreError, WriteContext, WriteOutcome,
};

use crate::cookie::decrypt_php_cookie;
use crate::encryption::{AppKey, PhpEncrypter};
use crate::php_serde::{self, PhpKey, PhpValue};

/// The name of the Redis connection Oxidize registers for the PHP app's Redis.
pub const REDIS_CONNECTION: &str = "oxidize.php-sessions";

/// `Store::SESSION_ID_LENGTH`.
const SESSION_ID_LENGTH: usize = 40;

/// Reads PHP sessions, and writes them back when enabled. Registered as a singleton by
/// [`crate::OxidizeServiceProvider`].
pub struct PhpSessions {
    cookie: String,
    encrypter: PhpEncrypter,
    encrypt: bool,
    serialization: Serialization,
    writes: bool,
    fail_closed: bool,
    store: Box<dyn PhpSessionStore>,
}

impl PhpSessions {
    /// Builds the reader from the configuration, checking it the way PHP would fail at runtime.
    pub fn new(config: &PhpSessionConfig) -> Result<Self, ConfigError> {
        if let Some(error) = &config.manifest_error {
            return Err(error.clone().into());
        }

        let key = AppKey::from_env(
            config.app_key.as_deref().unwrap_or_default(),
            config.app_cipher.as_deref(),
            config.app_previous_keys.as_deref(),
        )?;
        let encrypter = PhpEncrypter::new(key);

        let store: Box<dyn PhpSessionStore> = match config.driver.as_str() {
            "database" => database_store(config)?,
            "redis" => redis_store(config)?,
            "file" => Box::new(store::FileStore {
                path: config.files.clone().ok_or(ConfigError::MissingFilesPath)?,
                lifetime_minutes: config.lifetime,
            }),
            "cookie" => Box::new(store::CookieStore {
                encrypter: encrypter.clone(),
                lifetime_minutes: config.lifetime,
                attributes: config.cookie_attributes.clone(),
            }),
            driver => return Err(ConfigError::UnsupportedDriver(driver.to_owned())),
        };

        Self::with_store(config, encrypter, store)
    }

    /// Builds the reader around a store of your own.
    pub fn with_store(
        config: &PhpSessionConfig,
        encrypter: PhpEncrypter,
        store: Box<dyn PhpSessionStore>,
    ) -> Result<Self, ConfigError> {
        Ok(Self {
            cookie: config.cookie_name()?,
            encrypter,
            encrypt: config.encrypt,
            serialization: config.serialization,
            writes: config.writes,
            fail_closed: config.fail_closed,
            store,
        })
    }

    /// The session cookie's name.
    pub fn cookie_name(&self) -> &str {
        &self.cookie
    }

    /// The PHP app's encrypter, for its cookies.
    pub fn encrypter(&self) -> &PhpEncrypter {
        &self.encrypter
    }

    /// Whether `OXIDIZE_SESSION_WRITES` is on.
    pub fn writes_enabled(&self) -> bool {
        self.writes
    }

    /// Loads the session the request's cookies point to. A missing, invalid or expired session
    /// is empty. A store read failure produces a guest session unless fail-closed is enabled.
    pub async fn load(&self, cookies: &RequestCookies) -> Result<PhpSession, StoreError> {
        self.load_at(cookies, unix_now()).await
    }

    /// [`load`](Self::load) at a given time, in seconds since the Unix epoch.
    pub async fn load_at(
        &self,
        cookies: &RequestCookies,
        now: i64,
    ) -> Result<PhpSession, StoreError> {
        let Some(id) = self.session_id(cookies) else {
            return Ok(if cookies.get(&self.cookie).is_some() {
                PhpSession::invalid()
            } else {
                PhpSession::new(None, None, self.writes)
            });
        };

        let context = ReadContext { cookies, now };
        let decoded = match self.store.read(&id, &context).await {
            Ok(Some(payload)) => self.decode(&payload),
            Ok(None) => None,
            Err(StoreError::InvalidCookie) => return Ok(PhpSession::invalid()),
            Err(error) => {
                tracing::warn!("PHP session store read failed");
                if self.fail_closed {
                    return Err(error);
                }
                return Ok(PhpSession::invalid());
            }
        };

        Ok(PhpSession::new(Some(id), decoded, self.writes))
    }

    /// Saves what Rust changed in the session, at a given time. The stored session is read
    /// again, Rust's changes are replayed on it, and it's written back in its own format. A
    /// session that no longer exists isn't written. For the cookie driver, the returned value is
    /// the `Set-Cookie` header to send.
    pub async fn save_at(
        &self,
        session: &PhpSession,
        cookies: &RequestCookies,
        now: i64,
    ) -> Result<Option<String>, SessionWriteError> {
        let changes = session.take_changes();
        if changes.is_empty() {
            return Ok(None);
        }
        if !self.writes {
            return Err(SessionWriteError::Disabled);
        }
        let Some(id) = session.id() else {
            return Ok(None);
        };

        let context = ReadContext { cookies, now };
        let Some(payload) = self.store.read(id, &context).await? else {
            return Ok(None);
        };
        let Some(Decoded {
            mut attributes,
            json,
        }) = self.decode(&payload)
        else {
            return Err(SessionWriteError::Unreadable);
        };

        for change in &changes {
            change.apply(&mut attributes);
        }

        // Store::save() writes json_encode() or serialize() of the attributes...
        let encoded = if json {
            serde_json::to_vec(&PhpValue::Array(attributes).to_json()?)
                .map_err(|_| SessionWriteError::Serde)?
        } else {
            php_serde::serialize(&PhpValue::Array(attributes))
        };

        // EncryptedStore::prepareForStorage() is $encrypter->encrypt($data), which serializes
        // the payload string first...
        let stored = if self.encrypt {
            self.encrypter
                .encrypt(&PhpValue::String(encoded))?
                .into_bytes()
        } else {
            encoded
        };

        match self.store.write(id, &stored, &WriteContext { now }).await? {
            WriteOutcome::Cookie(header) => Ok(Some(header)),
            WriteOutcome::Written | WriteOutcome::Missing => Ok(None),
        }
    }

    /// `StartSession` reads the ID from the session cookie, and `Store::setId()` rejects
    /// anything that isn't 40 alphanumeric characters.
    fn session_id(&self, cookies: &RequestCookies) -> Option<String> {
        let value = cookies.get(&self.cookie)?;
        let id = String::from_utf8(decrypt_php_cookie(&self.encrypter, &self.cookie, value).ok()?)
            .ok()?;

        (id.len() == SESSION_ID_LENGTH && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
            .then_some(id)
    }

    /// `Store::readFromHandler()`: anything that doesn't decode to an array is an empty session.
    fn decode(&self, payload: &[u8]) -> Option<Decoded> {
        // EncryptedStore::prepareForUnserialize() is $encrypter->decrypt($data), which also
        // unserializes, so the plaintext is the payload as a PHP string...
        let decrypted;
        let payload = if self.encrypt {
            let PhpValue::String(bytes) = self
                .encrypter
                .decrypt(std::str::from_utf8(payload).ok()?)
                .ok()?
            else {
                return None;
            };
            decrypted = bytes;
            &decrypted
        } else {
            payload
        };

        let json = match self.serialization {
            Serialization::Json => true,
            Serialization::Php => false,
            Serialization::Auto => matches!(payload.first(), Some(b'{' | b'[')),
        };

        let value = if json {
            PhpValue::from_json(&serde_json::from_slice(payload).ok()?).ok()?
        } else {
            php_serde::unserialize(payload).ok()?
        };

        match value {
            PhpValue::Array(attributes) => Some(Decoded { attributes, json }),
            _ => None,
        }
    }
}

struct Decoded {
    attributes: Vec<(PhpKey, PhpValue)>,
    json: bool,
}

#[cfg(feature = "database")]
fn database_store(config: &PhpSessionConfig) -> Result<Box<dyn PhpSessionStore>, ConfigError> {
    Ok(Box::new(store::DatabaseStore {
        connection: config.connection.clone(),
        table: config.table.clone(),
        lifetime_minutes: config.lifetime,
    }))
}

#[cfg(not(feature = "database"))]
fn database_store(_: &PhpSessionConfig) -> Result<Box<dyn PhpSessionStore>, ConfigError> {
    Err(ConfigError::MissingFeature {
        driver: "database",
        features: "`database-sqlite`, `database-mysql` or `database-postgres`",
    })
}

#[cfg(feature = "redis")]
fn redis_store(config: &PhpSessionConfig) -> Result<Box<dyn PhpSessionStore>, ConfigError> {
    if let Some(store) = config.store.as_deref().filter(|store| *store != "redis") {
        return Err(ConfigError::UnsupportedStore(store.to_owned()));
    }

    Ok(Box::new(store::RedisStore {
        connection: REDIS_CONNECTION.to_owned(),
        key_prefix: format!("{}{}", config.redis_prefix()?, config.cache_prefix()?),
        lifetime_minutes: config.lifetime,
    }))
}

#[cfg(not(feature = "redis"))]
fn redis_store(_: &PhpSessionConfig) -> Result<Box<dyn PhpSessionStore>, ConfigError> {
    Err(ConfigError::MissingFeature {
        driver: "redis",
        features: "`redis`",
    })
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The PHP session of the current request. Loaded at most once per request and shared by the
/// extractor, [`PhpAuth`](crate::auth::PhpAuth) and [`PhpCsrf`](crate::csrf::PhpCsrf).
#[derive(Clone)]
pub struct PhpSession(Arc<SessionState>);

#[derive(Debug)]
struct SessionState {
    id: Option<String>,
    exists: bool,
    writable: bool,
    invalid: bool,
    data: Mutex<SessionData>,
}

#[derive(Debug, Default)]
struct SessionData {
    attributes: Vec<(PhpKey, PhpValue)>,
    changes: Vec<Change>,
}

/// One change Rust made, replayed on the stored session when it's saved.
#[derive(Debug, Clone)]
enum Change {
    Put(String, PhpValue),
    Forget(String),
    Flash(String, PhpValue),
}

impl Change {
    fn apply(&self, attributes: &mut Vec<(PhpKey, PhpValue)>) {
        match self {
            Self::Put(key, value) => arr::set(attributes, key, value.clone()),
            Self::Forget(key) => arr::forget(attributes, key),
            Self::Flash(key, value) => arr::flash(attributes, key, value.clone()),
        }
    }
}

impl std::fmt::Debug for PhpSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PhpSession")
            .field("invalid", &self.0.invalid)
            .finish_non_exhaustive()
    }
}

impl PhpSession {
    fn invalid() -> Self {
        Self(Arc::new(SessionState {
            id: None,
            exists: false,
            writable: false,
            invalid: true,
            data: Mutex::new(SessionData::default()),
        }))
    }

    #[cfg(feature = "database")]
    pub(crate) fn is_invalid(&self) -> bool {
        self.0.invalid
    }

    fn new(id: Option<String>, decoded: Option<Decoded>, writable: bool) -> Self {
        let exists = decoded.is_some();
        let attributes = decoded
            .map(|decoded| decoded.attributes)
            .unwrap_or_default();

        Self(Arc::new(SessionState {
            id,
            exists,
            writable,
            invalid: false,
            data: Mutex::new(SessionData {
                attributes,
                changes: Vec::new(),
            }),
        }))
    }

    /// An empty, read-only session, such as for a visitor without a PHP session.
    pub fn empty(id: Option<String>) -> Self {
        Self::new(id, None, false)
    }

    /// The session ID from the cookie, if it was a valid one.
    pub fn id(&self) -> Option<&str> {
        self.0.id.as_deref()
    }

    /// Whether the PHP app has this session stored, so writes can update it.
    pub fn exists(&self) -> bool {
        self.0.exists
    }

    /// Whether the session has no attributes, such as for a visitor without a PHP session.
    pub fn is_empty(&self) -> bool {
        self.data().attributes.is_empty()
    }

    /// Every attribute, in PHP's order.
    pub fn all(&self) -> Vec<(PhpKey, PhpValue)> {
        self.data().attributes.clone()
    }

    /// `session()->get($key)` with dot notation, as the raw PHP value.
    pub fn value(&self, key: &str) -> Option<PhpValue> {
        arr::get(&self.data().attributes, key).cloned()
    }

    /// `session()->get($key)` with dot notation, deserialized into `T` through its JSON form.
    /// Objects such as a flashed `ViewErrorBag` in PHP-serialized sessions have no JSON form;
    /// read those with [`value`](Self::value).
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, SessionValueError> {
        let Some(value) = self.value(key) else {
            return Ok(None);
        };

        serde_json::from_value(value.to_json()?)
            .map(Some)
            .map_err(|_| SessionValueError::Type)
    }

    /// `session()->has($key)`: the key exists and isn't null.
    pub fn has(&self, key: &str) -> bool {
        self.value(key).is_some_and(|value| value != PhpValue::Null)
    }

    /// The CSRF token, `_token`.
    pub fn csrf_token(&self) -> Option<String> {
        match self.value("_token")? {
            PhpValue::String(token) => String::from_utf8(token).ok(),
            _ => None,
        }
    }

    /// The logged-in user's ID on the `web` guard, read from the session as it is. To check the
    /// password fingerprint and the remember-me cookie as PHP does, protect the route with
    /// [`PhpAuth`](crate::auth::PhpAuth) instead.
    pub fn user_id<T: DeserializeOwned>(&self) -> Result<Option<T>, SessionValueError> {
        self.user_id_for("web")
    }

    /// The logged-in user's ID on a session guard: `login_{guard}_{sha1(SessionGuard::class)}`
    /// (`SessionGuard::getName()`).
    pub fn user_id_for<T: DeserializeOwned>(
        &self,
        guard: &str,
    ) -> Result<Option<T>, SessionValueError> {
        self.get(&login_key(guard))
    }

    /// `session()->put($key, $value)` with dot notation (`Arr::set`).
    ///
    /// Needs `OXIDIZE_SESSION_WRITES=true`. Concurrent PHP and Rust requests for the same
    /// session can overwrite each other's changes; see the [module docs](self#writing-sessions).
    pub fn put(&self, key: &str, value: impl Serialize) -> Result<(), SessionWriteError> {
        let value = PhpValue::from_json(
            &serde_json::to_value(value).map_err(|_| SessionWriteError::Serde)?,
        )?;

        self.put_value(key, value)
    }

    /// [`put`](Self::put) with a value in PHP's own form, such as an object read with
    /// [`value`](Self::value).
    pub fn put_value(&self, key: &str, value: PhpValue) -> Result<(), SessionWriteError> {
        self.change(Change::Put(key.to_owned(), value))
    }

    /// `session()->forget($key)` with dot notation (`Arr::forget`). Needs
    /// `OXIDIZE_SESSION_WRITES=true`.
    pub fn forget(&self, key: &str) -> Result<(), SessionWriteError> {
        self.change(Change::Forget(key.to_owned()))
    }

    /// `session()->flash($key, $value)`: the value is there for the PHP app's next request.
    /// Needs `OXIDIZE_SESSION_WRITES=true`.
    pub fn flash(&self, key: &str, value: impl Serialize) -> Result<(), SessionWriteError> {
        let value = PhpValue::from_json(
            &serde_json::to_value(value).map_err(|_| SessionWriteError::Serde)?,
        )?;

        self.change(Change::Flash(key.to_owned(), value))
    }

    /// Whether Rust changed the session in this request.
    pub fn is_dirty(&self) -> bool {
        !self.data().changes.is_empty()
    }

    fn change(&self, change: Change) -> Result<(), SessionWriteError> {
        if !self.0.writable {
            return Err(SessionWriteError::Disabled);
        }
        if !self.0.exists {
            return Err(SessionWriteError::NoSession);
        }

        let mut data = self.data();
        change.apply(&mut data.attributes);
        data.changes.push(change);

        Ok(())
    }

    fn take_changes(&self) -> Vec<Change> {
        std::mem::take(&mut self.data().changes)
    }

    fn data(&self) -> std::sync::MutexGuard<'_, SessionData> {
        self.0
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// `SessionGuard::getName()`.
pub fn login_key(guard: &str) -> String {
    format!("login_{guard}_{}", session_guard_hash())
}

/// `SessionGuard::getRecallerName()`.
pub fn recaller_name(guard: &str) -> String {
    format!("remember_{guard}_{}", session_guard_hash())
}

/// `sha1(SessionGuard::class)`, part of the session key and the remember-me cookie's name.
fn session_guard_hash() -> String {
    hex::encode(sha1::Sha1::digest(b"Illuminate\\Auth\\SessionGuard"))
}

/// A session value can't be read as the type asked for.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionValueError {
    #[error("the session value has no JSON form: {0}")]
    NotJson(#[from] php_serde::JsonError),
    #[error("the session value does not match the requested type")]
    Type,
}

/// The session can't be changed or saved.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionWriteError {
    #[error("PHP session writes are off; set OXIDIZE_SESSION_WRITES=true to allow them")]
    Disabled,
    #[error("the request has no PHP session to change, and Oxidize never creates one")]
    NoSession,
    #[error("the stored PHP session can't be decoded, so it wasn't overwritten")]
    Unreadable,
    #[error("the value has no PHP form: {0}")]
    Json(#[from] php_serde::JsonError),
    #[error("the session value could not be converted")]
    Serde,
    #[error("the session couldn't be encrypted: {0}")]
    Encrypt(#[from] crate::encryption::EncryptError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// The request's cookies and its PHP session, shared by everything that reads the session.
#[derive(Debug, Clone)]
struct RequestState {
    /// The cookies as the browser sent them, before the Rust app's `EncryptCookies` rewrites
    /// the `Cookie` header and drops the PHP app's cookies it can't decrypt.
    cookies: RequestCookies,
    session: Arc<OnceCell<PhpSession>>,
}

impl PhpSession {
    /// The request's PHP session, loading it on first use.
    pub async fn of(request: &Request) -> laravel::Result<Self> {
        Self::from_state(
            request.extension::<RequestState>().cloned(),
            request.headers(),
        )
        .await
    }

    async fn from_state(
        state: Option<RequestState>,
        headers: &laravel::axum::http::HeaderMap,
    ) -> laravel::Result<Self> {
        let sessions = laravel::resolve::<PhpSessions>().await?;

        let loaded = match state {
            Some(state) => state
                .session
                .get_or_try_init(|| sessions.load(&state.cookies))
                .await
                .cloned(),
            None => sessions.load(&RequestCookies::from_headers(headers)).await,
        };
        loaded.map_err(|_| laravel::abort(503))
    }

    /// The request's PHP session if something already loaded it, without loading it.
    pub fn loaded(request: &Request) -> Option<Self> {
        request.extension::<RequestState>()?.session.get().cloned()
    }

    /// The cookies the browser sent, as PHP reads them.
    pub fn cookies_of(request: &Request) -> RequestCookies {
        match request.extension::<RequestState>() {
            Some(state) => state.cookies.clone(),
            None => RequestCookies::from_headers(request.headers()),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for PhpSession {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Self::from_state(
            parts.extensions.get::<RequestState>().cloned(),
            &parts.headers,
        )
        .await
    }
}

/// Global middleware that keeps the original cookies, shares one [`PhpSession`] across the
/// request, and saves what Rust changed in it after the response.
#[middleware]
pub async fn track_php_session(mut request: Request, next: Next) -> laravel::Result<Response> {
    let state = RequestState {
        cookies: RequestCookies::from_headers(request.headers()),
        session: Arc::new(OnceCell::new()),
    };
    request.extensions_mut().insert(state.clone());
    // A copy from PHP's oxidize.shadow middleware mustn't change what the client's session holds...
    let shadow = crate::shadow::is_shadow(&request);

    let mut response = next.run(request).await;

    if let Some(session) = state
        .session
        .get()
        .filter(|session| !shadow && session.is_dirty())
    {
        let sessions = laravel::resolve::<PhpSessions>().await?;

        // Global middleware wrap the web group, so this cookie isn't re-encrypted with the
        // Rust app's key on the way out...
        if let Some(cookie) = sessions
            .save_at(session, &state.cookies, unix_now())
            .await?
        {
            let value = HeaderValue::try_from(cookie)?;
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }

    Ok(response)
}
