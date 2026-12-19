//! Laravel Sanctum's personal access tokens in the Rust app.
//!
//! [`PhpSanctum`] is a [`RequestGuard`] that mirrors `Laravel\Sanctum\Guard`: a user logged in
//! to the PHP session through one of `config('sanctum.guard')` first, as for a SPA, then the
//! bearer token, looked up in `personal_access_tokens` the way
//! `PersonalAccessToken::findToken()` does. Tokens the PHP app issued with `createToken()` work
//! on Rust routes, with their abilities and expiry. [`PhpAccessToken`] and [`PhpAbilities`] use
//! the token the guard authenticated the request with, so a request with both a PHP login and a
//! bearer token gets the session's transient token, as in PHP.
//!
//! ```ignore
//! // src/app.rs
//! providers.add(oxidize_laravel::OxidizeServiceProvider);
//! providers.add(oxidize_laravel::PhpSanctumServiceProvider::<User>::new());
//!
//! // src/routes/api.rs
//! route.middleware(Authenticate::via::<PhpSanctum<User>>()).group(|route| {
//!     route
//!         .get("/api/orders", orders::index)
//!         .middleware(PhpAbilities::all(["orders:read"]));
//! });
//!
//! // A handler that checks an ability itself...
//! pub async fn store(user: Authenticated<User>, token: PhpAccessToken) -> laravel::Result<..> {
//!     laravel::abort_unless(token.can("orders:create"), 403)?;
//! }
//! ```
//!
//! Sanctum updates `last_used_at` on every request. Oxidize leaves the table alone unless
//! `OXIDIZE_SANCTUM_LAST_USED=true`. Callbacks the PHP app sets with
//! `Sanctum::authenticateAccessTokensUsing()` or `getAccessTokenFromRequestUsing()`, and a
//! custom token model, don't apply to Rust routes.

use std::marker::PhantomData;
use std::sync::Arc;

use laravel::auth::{Authenticatable, RequestGuard, UserProvider};
use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::HeaderMap;
use laravel::axum::http::request::Parts;
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::errors::Status;
use laravel::foundation::ServiceProvider;
use laravel::http::{Middleware, Next, Request, Response, middleware};
use laravel::time::Timestamp;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::OnceCell;

use crate::auth::PhpAuth;
use crate::env::{Vars, php_int, php_truthy};
use crate::manifest::Manifest;
use crate::php_serde::PhpValue;
use crate::session::{PhpSession, login_key};

/// `config('sanctum')` and what the Rust app needs to read tokens.
#[derive(Debug, Clone)]
pub struct PhpSanctumConfig {
    /// `config('sanctum.guard')`: the session guards checked before the token.
    pub guards: Vec<String>,
    /// `config('sanctum.expiration')`: minutes a token lives after it's created, or `None`.
    pub expiration: Option<i64>,
    /// The morph class of the user model, which tokens hold in `tokenable_type`.
    /// `OXIDIZE_SANCTUM_TOKENABLE_TYPE` overrides it.
    pub tokenable_type: String,
    /// `config('app.timezone')`, in which Eloquent writes `created_at` and `expires_at`.
    pub timezone: String,
    /// `OXIDIZE_SANCTUM_LAST_USED=true`: update `last_used_at` like Sanctum.
    pub track_last_used: bool,
    /// The database connection of `personal_access_tokens`: `OXIDIZE_SANCTUM_CONNECTION`, or
    /// the default.
    pub connection: Option<String>,
}

impl PhpSanctumConfig {
    pub fn from_env(env: &Env) -> Self {
        Self::from_lookup(|name| env.get::<String>(name))
    }

    /// From the manifest when there is one, or else from Sanctum's defaults and `OXIDIZE_*`
    /// variables.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let vars = Vars(&lookup);
        let manifest = Manifest::locate(&lookup).ok().flatten();
        let sanctum = manifest
            .as_ref()
            .and_then(|manifest| manifest.sanctum.clone());

        let guards = sanctum
            .as_ref()
            .map(|sanctum| sanctum.guard.clone())
            .unwrap_or_else(|| {
                vec![
                    vars.oxidize_only("AUTH_GUARD")
                        .unwrap_or_else(|| "web".to_owned()),
                ]
            });

        Self {
            guards,
            expiration: vars
                .oxidize_only("SANCTUM_EXPIRATION")
                .map(|minutes| php_int(&minutes))
                .or_else(|| sanctum.as_ref().and_then(|sanctum| sanctum.expiration))
                .filter(|minutes| *minutes > 0),
            tokenable_type: vars
                .oxidize_only("SANCTUM_TOKENABLE_TYPE")
                .or_else(|| {
                    sanctum
                        .as_ref()
                        .and_then(|sanctum| sanctum.tokenable_type.clone())
                })
                .unwrap_or_else(|| "App\\Models\\User".to_owned()),
            timezone: manifest.as_ref().map_or_else(
                || "UTC".to_owned(),
                |manifest| manifest.app.timezone.clone(),
            ),
            track_last_used: vars
                .oxidize_only("SANCTUM_LAST_USED")
                .is_some_and(|value| php_truthy(&value)),
            connection: vars
                .oxidize_only("SANCTUM_CONNECTION")
                .filter(|connection| !connection.is_empty()),
        }
    }
}

/// A personal access token from `personal_access_tokens`, or Sanctum's `TransientToken` for a
/// user logged in through the PHP session, which may do everything.
///
/// Handlers take it as an extractor on routes protected by [`PhpSanctum`], and get the token the
/// guard authenticated the request with. Without a valid token or session user, the extractor
/// responds with a `401`.
#[derive(Debug, Clone)]
pub struct PhpAccessToken {
    id: Option<i64>,
    name: String,
    tokenable_id: TokenableId,
    abilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenableId {
    Int(i64),
    Text(String),
}

impl PhpAccessToken {
    /// `PersonalAccessToken::can()`: the token lists the ability or `*`.
    pub fn can(&self, ability: &str) -> bool {
        self.abilities
            .iter()
            .any(|granted| granted == "*" || granted == ability)
    }

    /// `PersonalAccessToken::cant()`.
    pub fn cant(&self, ability: &str) -> bool {
        !self.can(ability)
    }

    /// The token's abilities, `["*"]` for a transient token.
    pub fn abilities(&self) -> &[String] {
        &self.abilities
    }

    /// The row's ID, or `None` for a transient token.
    pub fn id(&self) -> Option<i64> {
        self.id
    }

    /// The name given to `createToken()`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the user logged in through the PHP session instead of a token.
    pub fn is_transient(&self) -> bool {
        self.id.is_none()
    }

    /// The owner's ID as text, as PHP's `tokenable_id`.
    pub fn tokenable_id(&self) -> String {
        match &self.tokenable_id {
            TokenableId::Int(id) => id.to_string(),
            TokenableId::Text(id) => id.clone(),
        }
    }

    fn transient(id: TokenableId) -> Self {
        Self {
            id: None,
            name: String::new(),
            tokenable_id: id,
            abilities: vec!["*".to_owned()],
        }
    }

    /// The request's valid bearer token, read once per request. `None` without one, or when
    /// [`PhpSanctumServiceProvider`] isn't registered.
    pub async fn of(request: &Request) -> laravel::Result<Option<Self>> {
        lookup(
            request.headers(),
            request.extension::<TokenState>().cloned(),
        )
        .await
    }
}

impl<S: Send + Sync> FromRequestParts<S> for PhpAccessToken {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let token_state = parts.extensions.get::<TokenState>().cloned();
        if let Some(token) = token_state
            .as_ref()
            .and_then(|state| state.authenticated.get())
        {
            return Ok(token.clone());
        }

        // Without the guard, nothing checked that the session's user still exists or kept
        // their password, so a bearer token on the request wins over the session's login.
        if let Some(token) = lookup(&parts.headers, token_state).await? {
            return Ok(token);
        }

        let session = PhpSession::from_request_parts(parts, state).await?;
        transient(&session)
            .await?
            .ok_or_else(|| laravel::abort(401))
    }
}

/// `Guard::__invoke()`: a user logged in to one of `sanctum.guard` gets a `TransientToken`.
async fn transient(session: &PhpSession) -> laravel::Result<Option<PhpAccessToken>> {
    if session.is_invalid() {
        return Ok(None);
    }

    let tokens = laravel::resolve::<PhpTokens>().await?;
    for guard in &tokens.config.guards {
        match session.value(&login_key(guard)) {
            Some(PhpValue::Int(id)) => {
                return Ok(Some(PhpAccessToken::transient(TokenableId::Int(id))));
            }
            Some(PhpValue::String(id)) if !id.is_empty() => {
                return Ok(Some(PhpAccessToken::transient(TokenableId::Text(
                    String::from_utf8_lossy(&id).into_owned(),
                ))));
            }
            _ => {}
        }
    }

    Ok(None)
}

/// Reads tokens. Registered by [`PhpSanctumServiceProvider`].
#[derive(Debug)]
pub struct PhpTokens {
    config: PhpSanctumConfig,
}

impl PhpTokens {
    pub fn new(config: PhpSanctumConfig) -> Self {
        Self { config }
    }

    /// `PersonalAccessToken::findToken()` and `Guard::isValidAccessToken()` for the token as the
    /// client sent it, at `now`.
    pub async fn find(
        &self,
        token: &str,
        now: Timestamp,
    ) -> laravel::Result<Option<PhpAccessToken>> {
        self.find_at(token, now, self.config.track_last_used).await
    }

    async fn find_at(
        &self,
        token: &str,
        now: Timestamp,
        track_last_used: bool,
    ) -> laravel::Result<Option<PhpAccessToken>> {
        let Some(lookup) = Lookup::parse(token) else {
            return Ok(None);
        };

        let row = match &lookup {
            Lookup::ById { id, .. } => self.row(laravel::db::col("id").eq(*id)).await?,
            Lookup::ByHash(hash) => self.row(laravel::db::col("token").eq(hash.clone())).await?,
        };
        let Some(row) = row else {
            return Ok(None);
        };

        // findToken(): hash_equals() on the stored hash...
        if let Lookup::ById { hash, .. } = &lookup
            && !bool::from(row.token.as_bytes().ct_eq(hash.as_bytes()))
        {
            return Ok(None);
        }

        if !self.is_valid(&row, now) {
            return Ok(None);
        }

        if track_last_used {
            use laravel::db::{col, values};

            self.table()
                .filter(col("id").eq(row.id))
                .update(values! { last_used_at: self.stored_now(now) })
                .await?;
        }

        Ok(Some(PhpAccessToken {
            id: Some(row.id),
            name: row.name,
            tokenable_id: row.tokenable_id,
            // The abilities column is JSON (the json cast); null or broken JSON grants nothing...
            abilities: row
                .abilities
                .and_then(|abilities| serde_json::from_str(&abilities).ok())
                .unwrap_or_default(),
        }))
    }

    /// `Guard::isValidAccessToken()`: within `sanctum.expiration` of its creation, before its
    /// own `expires_at`, and owned by the configured user model (`hasValidProvider()` and
    /// `supportsTokens()`).
    fn is_valid(&self, row: &Row, now: Timestamp) -> bool {
        if row.tokenable_type != self.config.tokenable_type {
            return false;
        }

        if let Some(minutes) = self.config.expiration {
            let Some(created_at) = row
                .created_at
                .map(|created_at| self.stored_instant(created_at))
            else {
                return false;
            };
            // created_at->gt(now()->subMinutes($expiration))...
            if created_at.as_second() <= now.as_second() - minutes * 60 {
                return false;
            }
        }

        // ! expires_at->isPast()...
        row.expires_at
            .map(|expires_at| self.stored_instant(expires_at))
            .is_none_or(|expires_at| expires_at.as_second() >= now.as_second())
    }

    async fn row(&self, condition: laravel::db::Condition) -> laravel::Result<Option<Row>> {
        type Columns<I> = (
            i64,
            String,
            I,
            String,
            String,
            Option<String>,
            Option<Timestamp>,
            Option<Timestamp>,
        );
        let columns = [
            "id",
            "tokenable_type",
            "tokenable_id",
            "name",
            "token",
            "abilities",
            "expires_at",
            "created_at",
        ];

        // morphs() makes tokenable_id an integer, uuidMorphs() and ulidMorphs() text...
        let query = self.table().select(columns).filter(condition);
        let row = match query.clone().first::<Columns<i64>>().await {
            Ok(row) => row.map(|row| Row::from_columns(row, TokenableId::Int)),
            Err(_) => query
                .first::<Columns<String>>()
                .await?
                .map(|row| Row::from_columns(row, TokenableId::Text)),
        };

        Ok(row)
    }

    fn table(&self) -> laravel::db::Builder {
        let query = laravel::db::table("personal_access_tokens");
        match &self.config.connection {
            Some(connection) => query.connection(connection.clone()),
            None => query,
        }
    }

    /// The framework reads a timestamp column without a zone as UTC; Eloquent wrote it in the
    /// app's timezone.
    fn stored_instant(&self, stored: Timestamp) -> Timestamp {
        stored
            .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
            .datetime()
            .in_tz(&self.config.timezone)
            .map_or(stored, |zoned| zoned.timestamp())
    }

    /// `now()` as Eloquent writes it: `Y-m-d H:i:s` in the app's timezone.
    fn stored_now(&self, now: Timestamp) -> String {
        now.in_tz(&self.config.timezone)
            .unwrap_or_else(|_| now.to_zoned_datetime(laravel::time::tz::TimeZone::UTC))
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string()
    }
}

#[derive(Debug)]
struct Row {
    id: i64,
    tokenable_type: String,
    tokenable_id: TokenableId,
    name: String,
    token: String,
    abilities: Option<String>,
    expires_at: Option<Timestamp>,
    created_at: Option<Timestamp>,
}

impl Row {
    #[allow(clippy::type_complexity)]
    fn from_columns<I>(
        (id, tokenable_type, tokenable_id, name, token, abilities, expires_at, created_at): (
            i64,
            String,
            I,
            String,
            String,
            Option<String>,
            Option<Timestamp>,
            Option<Timestamp>,
        ),
        wrap: fn(I) -> TokenableId,
    ) -> Self {
        Self {
            id,
            tokenable_type,
            tokenable_id: wrap(tokenable_id),
            name,
            token,
            abilities,
            expires_at,
            created_at,
        }
    }
}

/// How `findToken()` looks a token up.
#[derive(Debug, PartialEq, Eq)]
enum Lookup {
    /// `{id}|{secret}`: the row by ID, then the secret's SHA-256 compared in constant time.
    ById { id: i64, hash: String },
    /// A token without `|`: the row whose `token` is the SHA-256 of all of it.
    ByHash(String),
}

impl Lookup {
    /// `Guard::isValidBearerToken()` for integer keys, then `findToken()`.
    fn parse(token: &str) -> Option<Self> {
        if token.is_empty() {
            return None;
        }

        match token.split_once('|') {
            Some((id, secret)) => {
                // ctype_digit($id) && ! empty($token)...
                if id.is_empty()
                    || !id.bytes().all(|byte| byte.is_ascii_digit())
                    || secret.is_empty()
                    || secret == "0"
                {
                    return None;
                }
                Some(Self::ById {
                    id: id.parse().ok()?,
                    hash: sha256_hex(secret),
                })
            }
            None => Some(Self::ByHash(sha256_hex(token))),
        }
    }
}

fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// `Request::bearerToken()`: the text after the last `Bearer ` (any case) in the
/// `Authorization` header, up to a comma.
pub(crate) fn php_bearer_token(headers: &HeaderMap) -> Option<String> {
    let header = headers
        .get(laravel::axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let position = header.to_ascii_lowercase().rfind("bearer ")?;
    let token = &header[position + 7..];
    let token = token.split(',').next().unwrap_or(token);

    (!token.is_empty()).then(|| token.to_owned())
}

/// The token found for this request, shared by the guard, the extractor and
/// [`PhpThrottle`](crate::PhpThrottle).
#[derive(Debug, Clone, Default)]
struct TokenState {
    token: Arc<OnceCell<Option<PhpAccessToken>>>,
    /// The token `PhpSanctum` authenticated this request with, whether a session's
    /// `TransientToken` or a bearer token.
    authenticated: Arc<OnceCell<PhpAccessToken>>,
    /// A copy from PHP's `oxidize.shadow` middleware, which leaves `last_used_at` alone.
    shadow: bool,
}

fn record_authenticated(request: &mut Request, token: PhpAccessToken) {
    if let Some(state) = request.extension::<TokenState>() {
        let _ = state.authenticated.set(token);
        return;
    }

    let state = TokenState::default();
    let _ = state.authenticated.set(token);
    request.extensions_mut().insert(state);
}

fn tokenable_id<I: serde::Serialize>(id: &I) -> TokenableId {
    match serde_json::to_value(id) {
        Ok(serde_json::Value::Number(number)) => match number.as_i64() {
            Some(id) => TokenableId::Int(id),
            None => TokenableId::Text(number.to_string()),
        },
        Ok(serde_json::Value::String(id)) => TokenableId::Text(id),
        Ok(other) => TokenableId::Text(other.to_string()),
        Err(_) => TokenableId::Text(String::new()),
    }
}

async fn lookup(
    headers: &HeaderMap,
    state: Option<TokenState>,
) -> laravel::Result<Option<PhpAccessToken>> {
    let Some(token) = php_bearer_token(headers) else {
        return Ok(None);
    };
    let Ok(tokens) = laravel::resolve::<PhpTokens>().await else {
        return Ok(None);
    };

    let track = tokens.config.track_last_used && !state.as_ref().is_some_and(|state| state.shadow);
    let find = || async { tokens.find_at(&token, Timestamp::now(), track).await };
    match state {
        Some(state) => state.token.get_or_try_init(find).await.cloned(),
        None => find().await,
    }
}

/// Global middleware that lets one request look its token up once.
#[middleware]
async fn track_access_token(mut request: Request, next: Next) -> laravel::Result<Response> {
    let shadow = crate::shadow::is_shadow(&request);
    request.extensions_mut().insert(TokenState {
        token: Arc::default(),
        authenticated: Arc::default(),
        shadow,
    });
    Ok(next.run(request).await)
}

/// Authenticates requests like Sanctum's guard: a user logged in to the PHP session first, then
/// a personal access token. Register it with [`PhpSanctumServiceProvider`], then protect routes
/// with `Authenticate::via::<PhpSanctum<User>>()`.
pub struct PhpSanctum<U, P = laravel::model::Users<U>> {
    sessions: Vec<PhpAuth<U, P>>,
    provider: Arc<P>,
}

impl<U, P> RequestGuard for PhpSanctum<U, P>
where
    U: Authenticatable,
    U::Id: DeserializeOwned,
    P: UserProvider<User = U>,
{
    type User = U;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<U>> {
        for session in &self.sessions {
            if let Some(user) = session.session_user(request).await? {
                record_authenticated(
                    request,
                    PhpAccessToken::transient(tokenable_id(&user.auth_id())),
                );
                return Ok(Some(user));
            }
        }

        let Some(token) = PhpAccessToken::of(request).await? else {
            return Ok(None);
        };
        let id = match &token.tokenable_id {
            TokenableId::Int(id) => crate::auth::id_of::<U>(&PhpValue::Int(*id)),
            TokenableId::Text(id) => {
                crate::auth::id_of::<U>(&PhpValue::String(id.clone().into_bytes()))
            }
        };
        let Some(id) = id else {
            return Ok(None);
        };

        let Some(user) = self.provider.find(&id).await? else {
            return Ok(None);
        };

        record_authenticated(request, token);
        Ok(Some(user))
    }
}

/// Registers [`PhpSanctum<U, P>`](PhpSanctum) and the token lookup. Add it next to
/// [`OxidizeServiceProvider`](crate::OxidizeServiceProvider).
pub struct PhpSanctumServiceProvider<U, P = laravel::model::Users<U>> {
    _types: PhantomData<fn() -> (U, P)>,
}

impl<U, P> PhpSanctumServiceProvider<U, P> {
    pub fn new() -> Self {
        Self {
            _types: PhantomData,
        }
    }
}

impl<U, P> Default for PhpSanctumServiceProvider<U, P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U, P> ServiceProvider for PhpSanctumServiceProvider<U, P>
where
    U: Authenticatable,
    U::Id: DeserializeOwned,
    P: UserProvider<User = U>,
{
    fn config(&self, config: &mut Config, env: &Env) {
        if config.get::<PhpSanctumConfig>().is_none() {
            config.set(PhpSanctumConfig::from_env(env));
        }
    }

    fn register(&self, app: &mut Registrar) {
        app.middleware().prepend(track_access_token);

        app.singleton(async |app| {
            Ok(PhpTokens::new(
                app.config().section::<PhpSanctumConfig>().clone(),
            ))
        });

        app.singleton(async |app| {
            let config = app.config().section::<PhpSanctumConfig>();
            let mut sessions = Vec::with_capacity(config.guards.len());
            for guard in &config.guards {
                sessions.push(PhpAuth::<U, P>::build(&app, guard.clone()).await?);
            }
            let provider = match sessions.first() {
                Some(session) => session.provider().clone(),
                None => P::__resolve(app.clone()).await?,
            };

            Ok(PhpSanctum::<U, P> { sessions, provider })
        });
    }
}

/// Sanctum's `abilities` and `ability` middleware (`CheckAbilities`, `CheckForAnyAbility`): the
/// request's token must have all, or any, of the abilities. Put it after
/// `Authenticate::via::<PhpSanctum<User>>()`.
#[derive(Debug, Clone)]
pub struct PhpAbilities {
    abilities: Vec<String>,
    any: bool,
}

impl PhpAbilities {
    /// `abilities:a,b`: every ability.
    pub fn all<I: IntoIterator<Item = S>, S: Into<String>>(abilities: I) -> Self {
        Self {
            abilities: abilities.into_iter().map(Into::into).collect(),
            any: false,
        }
    }

    /// `ability:a,b`: at least one ability.
    pub fn any<I: IntoIterator<Item = S>, S: Into<String>>(abilities: I) -> Self {
        Self {
            abilities: abilities.into_iter().map(Into::into).collect(),
            any: true,
        }
    }
}

impl Middleware for PhpAbilities {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let token = if let Some(token) = request
            .extension::<TokenState>()
            .and_then(|state| state.authenticated.get())
        {
            token.clone()
        } else if let Some(token) = PhpAccessToken::of(&request).await? {
            // Without the guard, an unverified session login doesn't override a bearer token's
            // abilities (see `PhpAccessToken::from_request_parts`).
            token
        } else {
            transient(&PhpSession::of(&request).await?)
                .await?
                .ok_or_else(|| laravel::abort(401))?
        };

        let allowed = if self.any {
            self.abilities.iter().any(|ability| token.can(ability))
        } else {
            self.abilities.iter().all(|ability| token.can(ability))
        };
        if !allowed {
            return Err(laravel::Error::from(MissingAbility));
        }

        Ok(next.run(request).await)
    }
}

/// Sanctum's `MissingAbilityException`.
#[derive(Debug, thiserror::Error, Status)]
#[error("Invalid ability provided.")]
#[status(403)]
pub struct MissingAbility;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tokens_like_find_token() {
        assert_eq!(
            Lookup::parse("7|secret"),
            Some(Lookup::ById {
                id: 7,
                hash: sha256_hex("secret")
            })
        );
        assert_eq!(
            Lookup::parse("plain"),
            Some(Lookup::ByHash(sha256_hex("plain")))
        );
        assert_eq!(Lookup::parse("x|secret"), None);
        assert_eq!(Lookup::parse("7|"), None);
        assert_eq!(Lookup::parse("7|0"), None);
        assert_eq!(Lookup::parse(""), None);
    }

    #[test]
    fn reads_bearer_tokens_like_php() {
        let headers = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("authorization", value.parse().unwrap());
            headers
        };

        assert_eq!(
            php_bearer_token(&headers("Bearer 1|abc")).as_deref(),
            Some("1|abc")
        );
        assert_eq!(
            php_bearer_token(&headers("bearer 1|abc")).as_deref(),
            Some("1|abc")
        );
        assert_eq!(
            php_bearer_token(&headers("Bearer 1|abc,Basic x")).as_deref(),
            Some("1|abc")
        );
        assert_eq!(
            php_bearer_token(&headers("Basic x, Bearer 2|def")).as_deref(),
            Some("2|def")
        );
        assert_eq!(php_bearer_token(&headers("Basic x")), None);
        assert_eq!(php_bearer_token(&headers("Bearer ")), None);
    }
}
