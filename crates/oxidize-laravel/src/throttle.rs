//! Rate limits shared with the PHP app.
//!
//! [`PhpThrottle`] is PHP's `ThrottleRequests` middleware on the PHP app's cache: the same keys,
//! the same fixed-window counters (`RateLimiter::increment()`: a counter and a `:timer` key
//! holding the end of the window), and the same headers. A client that sends 40 requests to a
//! PHP route and 20 to a Rust route under the same limit has used 60.
//!
//! ```ignore
//! use oxidize_laravel::{PhpLimit, PhpThrottle};
//!
//! // Route::middleware('throttle:60,1')
//! route.get("/search", search::index).middleware(PhpThrottle::new(60, 1));
//!
//! // RateLimiter::for('api', fn ($request) => Limit::perMinute(60)->by($request->user()?->id ?: $request->ip()));
//! // Route::middleware('throttle:api')
//! route
//!     .get("/api/products", products::index)
//!     .middleware(PhpThrottle::named("api", PhpLimit::per_minute(60).by_user_or_ip()));
//! ```
//!
//! Laravel Rust's own `Throttle` uses a token bucket in the Rust cache, so it can't share a
//! limit with PHP. `throttleWithRedis()` (PHP's `ThrottleRequestsWithRedis`) counts differently
//! too and isn't supported.
//!
//! The counters live in `config('cache.limiter')`, or the default store, which must be the
//! `database` or `redis` store.

use std::time::Duration;

use laravel::errors::Status;
use laravel::http::{HeaderValue, Middleware, Next, Request, Response};
use md5::Md5;
use sha1::{Digest, Sha1};

use crate::cache::{PhpCache, PhpCacheStore, unix_now};
use crate::php_serde::PhpValue;
use crate::session::{PhpSession, PhpSessionConfig, login_key};

/// PHP's `ThrottleRequests` on the PHP app's cache. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct PhpThrottle {
    kind: Kind,
}

#[derive(Debug, Clone)]
enum Kind {
    /// `throttle:max,minutes,prefix`.
    Plain {
        max_attempts: u32,
        decay_seconds: u64,
        prefix: String,
    },
    /// `throttle:name`, for a limiter the PHP app defines with `RateLimiter::for()`.
    Named { name: String, limits: Vec<PhpLimit> },
}

/// One limit of a named limiter, as PHP's `Illuminate\Cache\RateLimiting\Limit`.
#[derive(Debug, Clone)]
pub struct PhpLimit {
    max_attempts: u32,
    decay_seconds: u64,
    by: By,
}

#[derive(Debug, Clone)]
enum By {
    /// `Limit::perMinute(60)` without `by()`: one counter for everyone.
    Nothing,
    /// `->by($request->ip())`.
    Ip,
    /// `->by($request->user()?->id ?: $request->ip())`.
    UserOrIp,
    /// `->by('a fixed key')`.
    Key(String),
}

impl PhpThrottle {
    /// `throttle:{max_attempts},{decay_minutes}`: counts each user, or each IP address for
    /// guests.
    pub fn new(max_attempts: u32, decay_minutes: u32) -> Self {
        Self {
            kind: Kind::Plain {
                max_attempts,
                decay_seconds: 60 * u64::from(decay_minutes),
                prefix: String::new(),
            },
        }
    }

    /// `throttle:{max},{minutes},{prefix}`: a separate counter for this group of routes.
    ///
    /// # Panics
    ///
    /// For a prefix that isn't printable ASCII. PHP passes keys through `htmlentities()`, and
    /// Oxidize mirrors that only for ASCII.
    #[must_use]
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        assert_ascii(&prefix, "the throttle prefix");
        if let Kind::Plain {
            prefix: current, ..
        } = &mut self.kind
        {
            *current = prefix;
        }
        self
    }

    /// `throttle:{name}`, for the limiter the PHP app defines with
    /// `RateLimiter::for('{name}', ...)`. Give the same limits it returns, so both apps count
    /// alike.
    ///
    /// # Panics
    ///
    /// For a name that isn't printable ASCII.
    pub fn named(name: impl Into<String>, limit: PhpLimit) -> Self {
        let name = name.into();
        assert_ascii(&name, "the limiter name");
        Self {
            kind: Kind::Named {
                name,
                limits: vec![limit],
            },
        }
    }

    /// Another limit of a named limiter that returns several (`return [Limit::..., Limit::...]`).
    /// Give each a different `by`, as PHP keys them by it.
    #[must_use]
    pub fn and(mut self, limit: PhpLimit) -> Self {
        if let Kind::Named { limits, .. } = &mut self.kind {
            limits.push(limit);
        }
        self
    }

    /// The counters for this request: key, maximum and decay.
    async fn limits(&self, request: &Request) -> laravel::Result<Vec<(String, u32, u64)>> {
        match &self.kind {
            // ThrottleRequests::resolveRequestSignature(): sha1 of the user's ID, or of the
            // route's domain and the IP address. Rust routes have no PHP domain, so it's empty...
            Kind::Plain {
                max_attempts,
                decay_seconds,
                prefix,
            } => {
                let signature = match php_user_id(request).await? {
                    Some(id) => sha1_hex(&id),
                    None => sha1_hex(&format!("|{}", request.ip())),
                };
                Ok(vec![(
                    format!("{prefix}{signature}"),
                    *max_attempts,
                    *decay_seconds,
                )])
            }
            // handleRequestUsingNamedLimiter(): md5 of the limiter's name and the limit's key...
            Kind::Named { name, limits } => {
                let mut resolved = Vec::with_capacity(limits.len());
                for limit in limits {
                    let key = match &limit.by {
                        By::Nothing => String::new(),
                        By::Ip => request.ip().to_string(),
                        By::UserOrIp => match php_user_id(request).await? {
                            Some(id) => id,
                            None => request.ip().to_string(),
                        },
                        By::Key(key) => key.clone(),
                    };
                    resolved.push((
                        md5_hex(&format!("{name}{key}")),
                        limit.max_attempts,
                        limit.decay_seconds,
                    ));
                }
                Ok(resolved)
            }
        }
    }
}

impl PhpLimit {
    /// `Limit::perSecond($max)`.
    pub fn per_second(max_attempts: u32) -> Self {
        Self::new(max_attempts, 1)
    }

    /// `Limit::perMinute($max)`.
    pub fn per_minute(max_attempts: u32) -> Self {
        Self::new(max_attempts, 60)
    }

    /// `Limit::perMinutes($decayMinutes, $max)`.
    pub fn per_minutes(decay_minutes: u32, max_attempts: u32) -> Self {
        Self::new(max_attempts, 60 * u64::from(decay_minutes))
    }

    /// `Limit::perHour($max)`.
    pub fn per_hour(max_attempts: u32) -> Self {
        Self::new(max_attempts, 3600)
    }

    /// `Limit::perDay($max)`.
    pub fn per_day(max_attempts: u32) -> Self {
        Self::new(max_attempts, 86_400)
    }

    fn new(max_attempts: u32, decay_seconds: u64) -> Self {
        Self {
            max_attempts,
            decay_seconds,
            by: By::Nothing,
        }
    }

    /// `->by($request->ip())`.
    #[must_use]
    pub fn by_ip(mut self) -> Self {
        self.by = By::Ip;
        self
    }

    /// `->by($request->user()?->id ?: $request->ip())`, the most common named limiter.
    #[must_use]
    pub fn by_user_or_ip(mut self) -> Self {
        self.by = By::UserOrIp;
        self
    }

    /// `->by('{key}')` with a fixed key.
    ///
    /// # Panics
    ///
    /// For a key that isn't printable ASCII.
    #[must_use]
    pub fn by(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        assert_ascii(&key, "the limit key");
        self.by = By::Key(key);
        self
    }
}

impl Middleware for PhpThrottle {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        // PHP already counted the request it copied...
        if crate::shadow::is_shadow(&request) {
            return Ok(next.run(request).await);
        }

        let cache = laravel::resolve::<PhpCache>().await?;
        let store = cache.limiter_store()?;
        let limits = self.limits(&request).await?;

        // ThrottleRequests::handleRequest(): check every limit, then count every limit...
        for (key, max_attempts, _) in &limits {
            if too_many_attempts(store, key, *max_attempts).await? {
                let retry_after = available_in(store, key).await?;
                return Err(laravel::Error::new(429, TooManyAttempts)
                    .with_header("x-ratelimit-limit", *max_attempts)
                    .with_header("x-ratelimit-remaining", 0)
                    .with_header("retry-after", retry_after)
                    .with_header("x-ratelimit-reset", unix_now() + retry_after));
            }
        }
        for (key, _, decay_seconds) in &limits {
            hit(store, key, *decay_seconds).await?;
        }

        let mut response = next.run(request).await;

        for (key, max_attempts, _) in &limits {
            let remaining = i64::from(*max_attempts)
                .saturating_sub(attempts(store, key).await?)
                .max(0);
            add_headers(&mut response, *max_attempts, remaining);
        }

        Ok(response)
    }
}

/// `ThrottleRequestsException`: the PHP app's message, with a `429`.
#[derive(Debug, thiserror::Error, Status)]
#[error("Too Many Attempts.")]
#[status(429)]
pub struct TooManyAttempts;

/// `ThrottleRequests::getHeaders()` for a response: an inner limit that already reported fewer
/// remaining attempts keeps its headers.
fn add_headers(response: &mut Response, max_attempts: u32, remaining: i64) {
    let headers = response.headers_mut();
    let reported = headers
        .get("x-ratelimit-remaining")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok());
    if reported.is_some_and(|reported| reported <= remaining) {
        return;
    }

    headers.insert("x-ratelimit-limit", HeaderValue::from(max_attempts));
    headers.insert("x-ratelimit-remaining", HeaderValue::from(remaining));
}

/// `RateLimiter::tooManyAttempts()`: over the limit while the window's timer exists. A counter
/// left without its timer is reset.
pub(crate) async fn too_many_attempts(
    store: &PhpCacheStore,
    key: &str,
    max_attempts: u32,
) -> laravel::Result<bool> {
    let key = clean_key(key);
    if attempts(store, &key).await? >= i64::from(max_attempts) {
        if store.has(&format!("{key}:timer")).await? {
            return Ok(true);
        }
        store.forget(&key).await?;
    }

    Ok(false)
}

/// `RateLimiter::increment()`: starts the window's timer and counter if they're missing, then
/// counts the hit. Returns the hits in this window.
pub(crate) async fn hit(
    store: &PhpCacheStore,
    key: &str,
    decay_seconds: u64,
) -> laravel::Result<i64> {
    let key = clean_key(key);
    let decay = Duration::from_secs(decay_seconds);
    let available_at = unix_now().saturating_add(i64::try_from(decay_seconds).unwrap_or(i64::MAX));

    store
        .add_value(&format!("{key}:timer"), &PhpValue::Int(available_at), decay)
        .await?;
    let added = store.add_value(&key, &PhpValue::Int(0), decay).await?;
    let hits = store.increment(&key, 1).await?.unwrap_or(0);

    if !added && hits == 1 {
        store.put_value(&key, &PhpValue::Int(1), decay).await?;
    }

    Ok(hits)
}

/// `RateLimiter::attempts()`: the counter, `0` when missing.
pub(crate) async fn attempts(store: &PhpCacheStore, key: &str) -> laravel::Result<i64> {
    Ok(match store.get_value(&clean_key(key)).await? {
        Some(PhpValue::Int(hits)) => hits,
        #[allow(clippy::cast_possible_truncation)]
        Some(PhpValue::Float(hits)) => hits as i64,
        _ => 0,
    })
}

/// `RateLimiter::availableIn()`: seconds until the window ends.
pub(crate) async fn available_in(store: &PhpCacheStore, key: &str) -> laravel::Result<i64> {
    let ends = match store
        .get_value(&format!("{}:timer", clean_key(key)))
        .await?
    {
        Some(PhpValue::Int(ends)) => ends,
        _ => 0,
    };
    Ok((ends - unix_now()).max(0))
}

/// `RateLimiter::cleanRateLimiterKey()`, `preg_replace('/&([a-z])[a-z]+;/i', '$1',
/// htmlentities($key))`, for ASCII: `&amp;` becomes `a`, `&quot;` `q`, `&lt;` `l` and `&gt;`
/// `g`, while `'` (`&#039;`) has no letters and stays encoded.
pub(crate) fn clean_key(key: &str) -> String {
    let mut cleaned = String::with_capacity(key.len());
    for character in key.chars() {
        match character {
            '&' => cleaned.push('a'),
            '"' => cleaned.push('q'),
            '<' => cleaned.push('l'),
            '>' => cleaned.push('g'),
            '\'' => cleaned.push_str("&#039;"),
            other => cleaned.push(other),
        }
    }
    cleaned
}

fn assert_ascii(value: &str, what: &str) {
    assert!(
        value.bytes().all(|byte| (0x20..0x7f).contains(&byte)),
        "{what} must be printable ASCII to match PHP's keys: {value:?}"
    );
}

/// The ID of the user PHP's `$request->user()` would see: the one logged in to the PHP
/// session's guard, else, with Sanctum registered, the owner of the bearer token.
pub(crate) async fn php_user_id(request: &Request) -> laravel::Result<Option<String>> {
    let session = PhpSession::of(request).await?;
    let guard = laravel::config()
        .section::<PhpSessionConfig>()
        .auth_guard
        .clone();

    match session.value(&login_key(&guard)) {
        Some(PhpValue::Int(id)) => return Ok(Some(id.to_string())),
        Some(PhpValue::String(id)) if !id.is_empty() => {
            return Ok(Some(String::from_utf8_lossy(&id).into_owned()));
        }
        _ => {}
    }

    #[cfg(feature = "database")]
    if let Some(token) = crate::sanctum::PhpAccessToken::of(request).await? {
        return Ok(Some(token.tokenable_id().to_owned()));
    }

    Ok(None)
}

fn sha1_hex(value: &str) -> String {
    hex::encode(Sha1::digest(value.as_bytes()))
}

fn md5_hex(value: &str) -> String {
    hex::encode(Md5::digest(value.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_keys_like_php() {
        assert_eq!(
            clean_key("da15ed1a6fe5c8c880a768e31a9a97cebebd71ef"),
            "da15ed1a6fe5c8c880a768e31a9a97cebebd71ef"
        );
        assert_eq!(clean_key("a&b\"c<d>e'f"), "aabqcldge&#039;f");
    }

    #[test]
    fn hashes_like_php() {
        // sha1('|203.0.113.7') and md5('api1'), from fixtures/cache/rate-limiter.json...
        assert_eq!(
            sha1_hex("|203.0.113.7"),
            "da15ed1a6fe5c8c880a768e31a9a97cebebd71ef"
        );
        assert_eq!(sha1_hex("1"), "356a192b7913b04c54574d18c28d46e6395428ab");
        assert_eq!(md5_hex("api1"), "f1f70ec40aaa556905d4a030501c0ba4");
        assert_eq!(
            md5_hex("api203.0.113.7"),
            "612d642bf406e1621bc2a25ded228557"
        );
    }
}
