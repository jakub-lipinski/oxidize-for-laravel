//! Authenticating Rust requests as the user the PHP app logged in.
//!
//! [`PhpAuth`] is a [`RequestGuard`] that mirrors `Illuminate\Auth\SessionGuard::user()`: the
//! user ID in the PHP session first, then the remember-me cookie, and, as PHP's
//! `AuthenticateSession` middleware does, a check of the password fingerprint so a password
//! change in PHP also logs the user out of Rust routes.
//!
//! ```ignore
//! // src/app.rs
//! .with_providers(|providers| {
//!     providers.add(oxidize_laravel::OxidizeServiceProvider);
//!     providers.add(oxidize_laravel::auth::PhpAuthServiceProvider::<User>::new());
//! })
//!
//! // src/routes/web.rs
//! route.middleware(Authenticate::via::<PhpAuth<User>>()).group(|route| {
//!     route.get("/account", account::show); // takes Authenticated<User>
//! });
//! ```

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use laravel::auth::{Authenticatable, RequestGuard, UserProvider};
use laravel::container::Registrar;
use laravel::errors::Status;
use laravel::foundation::ServiceProvider;
use laravel::http::{IntoResponse, Method, Middleware, Next, Redirect, Request, Response};
use serde::de::DeserializeOwned;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::cookie::decrypt_php_cookie;
use crate::php_serde::{self, PhpValue};
use crate::session::{PhpSession, PhpSessionConfig, PhpSessions, login_key, recaller_name};

/// Authenticates requests as the user logged in to the PHP app, loading them through the
/// provider `P`, by default the app's model through [`laravel::model::Users`].
///
/// Register it with [`PhpAuthServiceProvider`], then protect routes with
/// `Authenticate::via::<PhpAuth<User>>()`.
pub struct PhpAuth<U, P = laravel::model::Users<U>> {
    guard: String,
    authenticate_session: bool,
    /// `config('app.key')` as written, which `SessionGuard` uses as the password HMAC key.
    hash_key: String,
    sessions: Arc<PhpSessions>,
    provider: Arc<P>,
    _user: PhantomData<fn() -> U>,
}

impl<U, P> RequestGuard for PhpAuth<U, P>
where
    U: Authenticatable,
    U::Id: DeserializeOwned,
    P: UserProvider<User = U>,
{
    type User = U;

    /// A guest is `Ok(None)`, so `Authenticate::via(..).optional()` and `.or::<G>()` work. The
    /// rejection that `Authenticate` then gives a guest is what the provider turns into the
    /// redirect to `OXIDIZE_LOGIN_URL`.
    async fn user(&self, request: &mut Request) -> laravel::Result<Option<U>> {
        self.session_user(request).await
    }
}

impl<U, P> PhpAuth<U, P>
where
    U: Authenticatable,
    U::Id: DeserializeOwned,
    P: UserProvider<User = U>,
{
    /// Builds the guard for a PHP guard, as [`PhpAuthServiceProvider`] registers it.
    pub(crate) async fn build(
        app: &laravel::container::Container,
        guard: String,
    ) -> laravel::Result<Self> {
        let config = app.config().section::<PhpSessionConfig>();

        Ok(Self {
            guard,
            authenticate_session: config.authenticate_session,
            hash_key: config
                .app_key
                .clone()
                .unwrap_or_else(|| "base-key-for-password-hash-mac".to_owned()),
            sessions: app.resolve::<PhpSessions>().await?,
            // How the framework itself builds a session guard's provider...
            provider: P::__resolve(app.clone()).await?,
            _user: PhantomData,
        })
    }

    /// The user's provider, shared with guards built on this one.
    pub(crate) fn provider(&self) -> &Arc<P> {
        &self.provider
    }

    /// `SessionGuard::user()` without the guest handling: the user, or `None`.
    pub(crate) async fn session_user(&self, request: &Request) -> laravel::Result<Option<U>> {
        let session = PhpSession::of(request).await?;
        if session.is_invalid() {
            return Ok(None);
        }

        // SessionGuard::user(): the ID in the session first...
        let mut user = match session
            .value(&login_key(&self.guard))
            .and_then(|id| id_of::<U>(&id))
        {
            Some(id) => self.provider.find(&id).await?,
            None => None,
        };

        // ...then the remember-me cookie, when the session has no user...
        if user.is_none() {
            let cookies = PhpSession::cookies_of(request);
            let name = recaller_name(&self.guard);

            if let Some(recaller) = cookies
                .get(&name)
                .and_then(|value| decrypt_php_cookie(self.sessions.encrypter(), &name, value).ok())
                .and_then(|plaintext| Recaller::parse(&plaintext))
            {
                user = self.user_from_recaller(&recaller).await?;
            }
        }

        let Some(user) = user else {
            return Ok(None);
        };

        if self.authenticate_session && !self.password_hash_matches(&session, &user) {
            return Ok(None);
        }

        Ok(Some(user))
    }

    /// `SessionGuard::userFromRecaller()` with `EloquentUserProvider::retrieveByToken()`: the
    /// user's remember token must equal the cookie's, and the cookie's password fingerprint
    /// must match the user's current password.
    async fn user_from_recaller(&self, recaller: &Recaller) -> laravel::Result<Option<U>> {
        let Some(id) = id_from_string::<U>(&recaller.id) else {
            return Ok(None);
        };
        let Some(user) = self.provider.find(&id).await? else {
            return Ok(None);
        };

        let token_matches = user
            .remember_token()
            .filter(|token| !token.is_empty())
            .is_some_and(|token| bool::from(token.as_bytes().ct_eq(recaller.token.as_bytes())));
        if !token_matches {
            return Ok(None);
        }

        let Some(password) = user.auth_password() else {
            return Ok(None);
        };

        Ok(self
            .fingerprint_matches(password.as_str(), &recaller.hash)
            .then_some(user))
    }

    /// `AuthenticateSession`: a session holding `password_hash_{guard}` must hold the current
    /// password's fingerprint. A session without one passes, as PHP stores it then.
    fn password_hash_matches(&self, session: &PhpSession, user: &U) -> bool {
        let Some(password) = user.auth_password() else {
            return true;
        };

        match session.value(&format!("password_hash_{}", self.guard)) {
            None => true,
            Some(PhpValue::String(stored)) => std::str::from_utf8(&stored)
                .is_ok_and(|stored| self.fingerprint_matches(password.as_str(), stored)),
            Some(_) => false,
        }
    }

    /// `AuthenticateSession::validatePasswordHash()`: the HMAC from
    /// `SessionGuard::hashPasswordForCookie()`, or the raw hash older sessions and cookies hold.
    fn fingerprint_matches(&self, password: &str, stored: &str) -> bool {
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(self.hash_key.as_bytes())
            .expect("HMAC accepts keys of any length");
        mac.update(password.as_bytes());
        let fingerprint = hex::encode(mac.finalize().into_bytes());

        bool::from(fingerprint.as_bytes().ct_eq(stored.as_bytes()))
            || bool::from(password.as_bytes().ct_eq(stored.as_bytes()))
    }
}

/// The user ID as the session stores it, in the user type's ID.
pub(crate) fn id_of<U: Authenticatable>(value: &PhpValue) -> Option<U::Id>
where
    U::Id: DeserializeOwned,
{
    serde_json::from_value(value.to_json().ok()?).ok()
}

/// The user ID from the remember-me cookie, which is always text: `"42"` for an integer ID.
fn id_from_string<U: Authenticatable>(id: &str) -> Option<U::Id>
where
    U::Id: DeserializeOwned,
{
    serde_json::from_value(serde_json::Value::String(id.to_owned()))
        .ok()
        .or_else(|| serde_json::from_str(id).ok())
}

/// `Illuminate\Auth\Recaller`: `id|token|password fingerprint`.
#[derive(Debug, PartialEq, Eq)]
struct Recaller {
    id: String,
    token: String,
    hash: String,
}

impl Recaller {
    /// `new Recaller()` and `valid()`: the value may be PHP-serialized, needs at least three
    /// `|`-separated segments, and a non-blank ID and token.
    fn parse(plaintext: &[u8]) -> Option<Self> {
        // `@unserialize($recaller) ?: $recaller`: a falsy result keeps the raw value, and any
        // other value that isn't a string makes the recaller invalid...
        let value = match php_serde::unserialize(plaintext) {
            Ok(PhpValue::String(unserialized)) => unserialized,
            Ok(value) if !is_falsy(&value) => return None,
            _ => plaintext.to_vec(),
        };
        let value = String::from_utf8(value).ok()?;

        let segments: Vec<&str> = value.split('|').collect();
        let blank = |segment: &str| {
            segment
                .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
                .is_empty()
        };
        if segments.len() < 3 || blank(segments[0]) || blank(segments[1]) {
            return None;
        }

        Some(Self {
            id: segments[0].to_owned(),
            token: segments[1].to_owned(),
            // explode('|', $recaller, 4)[2]...
            hash: value.split('|').nth(2)?.to_owned(),
        })
    }
}

/// PHP's falsy values that `unserialize()` can return, besides strings.
fn is_falsy(value: &PhpValue) -> bool {
    match value {
        PhpValue::Null | PhpValue::Bool(false) | PhpValue::Int(0) => true,
        PhpValue::Float(float) => *float == 0.0,
        PhpValue::Array(entries) => entries.is_empty(),
        _ => false,
    }
}

/// The type name of the error `Authenticate` rejects a guest with.
pub(crate) const UNAUTHENTICATED: &str = "laravel::auth::middleware::Unauthenticated";

/// The redirect to `OXIDIZE_LOGIN_URL`, or `None` when it isn't set.
pub(crate) fn login_redirect(request: &Request) -> Option<Response> {
    let app_config = laravel::config();
    let login_url = app_config
        .section::<PhpSessionConfig>()
        .login_url
        .as_deref()?;

    Some(redirect_guest(request, login_url))
}

/// The redirect to a PHP page that sends the user back afterwards, keeping the page they wanted
/// as PHP understands it: in the session's `url.intended` when writes are on and the session
/// exists, otherwise as a `redirect` query parameter for the PHP page to read. Like Laravel's
/// `Redirector::guest()`, only `GET` requests remember where they were going.
fn redirect_guest(request: &Request, url: &str) -> Response {
    if *request.method() != Method::GET {
        return Redirect::to(url.to_owned()).into_response();
    }
    let intended = request.full_url();

    let session = PhpSession::loaded(request);
    let stored = session
        .is_some_and(|session| session.exists() && session.put("url.intended", &intended).is_ok());

    let location = if stored {
        url.to_owned()
    } else {
        let separator = if url.contains('?') { '&' } else { '?' };
        format!("{url}{separator}redirect={}", raw_url_encode(&intended))
    };

    Redirect::to(location).into_response()
}

/// PHP's `password.confirm` middleware (`Illuminate\Auth\Middleware\RequirePassword`): lets a
/// request through when the user confirmed their password in the PHP app recently enough, which
/// is `config('auth.password_timeout')` unless [`timeout`](Self::timeout) says otherwise.
///
/// Browsers go to `OXIDIZE_CONFIRM_PASSWORD_URL`, the PHP page that asks for the password. JSON
/// requests, and every request without that setting, get PHP's `423`.
///
/// It checks only the time in the PHP session, so add it after [`PhpAuth`]:
///
/// ```ignore
/// route
///     .get("/billing", billing::show)
///     .middleware(Authenticate::via::<PhpAuth<User>>())
///     .middleware(PhpRequirePassword::new());
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct PhpRequirePassword {
    timeout: Option<Duration>,
}

impl PhpRequirePassword {
    pub fn new() -> Self {
        Self::default()
    }

    /// How long a confirmation lasts on this route, like `password.confirm:,900` in PHP.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

impl Middleware for PhpRequirePassword {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let app_config = laravel::config();
        let config = app_config.section::<PhpSessionConfig>();
        let timeout = self.timeout.map_or(config.password_timeout, |timeout| {
            i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX)
        });

        // `Store::passwordConfirmed()` stores a Unix time, and a session without one counts as
        // confirmed in 1970...
        let confirmed_at = match PhpSession::of(&request)
            .await?
            .value("auth.password_confirmed_at")
        {
            Some(PhpValue::Int(time)) => time,
            _ => 0,
        };
        let age = laravel::now()
            .timestamp()
            .as_second()
            .saturating_sub(confirmed_at);
        if age <= timeout {
            return Ok(next.run(request).await);
        }

        match config.confirm_password_url.as_deref() {
            Some(url) if !request.expects_json() => Ok(redirect_guest(&request, url)),
            _ => Err(laravel::Error::from(PasswordConfirmationRequired)),
        }
    }
}

/// The user hasn't confirmed their password in the PHP app recently enough.
#[derive(Debug, thiserror::Error, Status)]
#[error("Password confirmation required.")]
#[status(423)]
pub struct PasswordConfirmationRequired;

/// PHP's `rawurlencode()`.
fn raw_url_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Registers [`PhpAuth<U, P>`](PhpAuth) in the container, so routes can use
/// `Authenticate::via::<PhpAuth<U>>()`. Add it next to [`OxidizeServiceProvider`](crate::OxidizeServiceProvider).
pub struct PhpAuthServiceProvider<U, P = laravel::model::Users<U>> {
    guard: Option<String>,
    _types: PhantomData<fn() -> (U, P)>,
}

impl<U, P> PhpAuthServiceProvider<U, P> {
    pub fn new() -> Self {
        Self {
            guard: None,
            _types: PhantomData,
        }
    }

    /// Reads another PHP guard than `OXIDIZE_AUTH_GUARD` (default `web`), such as `admin`.
    #[must_use]
    pub fn guard(mut self, guard: impl Into<String>) -> Self {
        self.guard = Some(guard.into());
        self
    }
}

impl<U, P> Default for PhpAuthServiceProvider<U, P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U, P> ServiceProvider for PhpAuthServiceProvider<U, P>
where
    U: Authenticatable,
    U::Id: DeserializeOwned,
    P: UserProvider<User = U>,
{
    fn register(&self, app: &mut Registrar) {
        let guard = self.guard.clone();
        crate::probe::register_guard(guard.clone().unwrap_or_else(|| {
            app.config()
                .section::<PhpSessionConfig>()
                .auth_guard
                .clone()
        }));

        app.singleton(move |app| {
            let guard = guard.clone();

            async move {
                let config = app.config().section::<PhpSessionConfig>();
                let guard = guard.unwrap_or_else(|| config.auth_guard.clone());

                PhpAuth::<U, P>::build(&app, guard).await
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_recallers_like_php() {
        let recaller = Recaller::parse(b"1|token|hash").unwrap();
        assert_eq!(
            recaller,
            Recaller {
                id: "1".into(),
                token: "token".into(),
                hash: "hash".into()
            }
        );

        // explode('|', $value, 4)[2] keeps only the third segment...
        assert_eq!(Recaller::parse(b"1|token|hash|extra").unwrap().hash, "hash");
        assert_eq!(Recaller::parse(br#"s:12:"1|token|hash";"#).unwrap().id, "1");

        assert_eq!(Recaller::parse(b"1|token"), None);
        assert_eq!(Recaller::parse(b" |token|hash"), None);
        assert_eq!(Recaller::parse(b"1| |hash"), None);
        assert_eq!(Recaller::parse(b"a:0:{}"), None);
    }

    #[test]
    fn encodes_like_rawurlencode() {
        assert_eq!(
            raw_url_encode("http://localhost:8080/account?tab=orders&x=a b"),
            "http%3A%2F%2Flocalhost%3A8080%2Faccount%3Ftab%3Dorders%26x%3Da%20b"
        );
    }
}
