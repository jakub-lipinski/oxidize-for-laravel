---
name: oxidize-php-auth-and-csrf
description: Authenticates Laravel Rust requests as the user logged in to the Laravel PHP app or holding a Sanctum token it issued, and checks PHP CSRF tokens and password confirmations on Rust routes, with Oxidize's PhpAuth, PhpSanctum, PhpCsrf and PhpRequirePassword. Use when a Rust route needs the current user, must be limited to logged-in users or token abilities, redirects guests to the PHP login page, uses password.confirm or two-factor login in PHP, or accepts a POST from a form or script rendered by PHP.
---

# PHP login and CSRF in Rust routes

Users log in, log out and change passwords in the PHP app. Rust never has its own login for them: it reads the PHP login through `PhpAuth`.

## Setup

`php artisan oxidize:install` already registers both providers in `rust/src/app.rs`:

```rust
.with_providers(|providers| {
    providers.add(oxidize_laravel::OxidizeServiceProvider);
    providers.add(oxidize_laravel::PhpAuthServiceProvider::<User>::new());
})
```

The Rust `User` model maps the PHP users table (`#[model(table = "...")]` when it isn't `users`). `PhpAuthServiceProvider::<User>` is registered per user type. For a second PHP guard with its own model, add `PhpAuthServiceProvider::<Admin>::new().guard("admin")`.

## Protected routes

```rust
use laravel::auth::{Authenticate, Authenticated};
use oxidize_laravel::PhpAuth;

route
    .get("/account", account::show)
    .middleware(Authenticate::via::<PhpAuth<User>>());

pub async fn show(Authenticated(user): Authenticated<User>) -> Json<Value> {
    Json(json!({ "id": user.id, "name": user.name }))
}
```

Guests get a 401. To send browsers to the PHP login page instead, set `OXIDIZE_LOGIN_URL=/login` in the Rust app. JSON requests still get the 401. With `OXIDIZE_SESSION_WRITES=true`, Rust also stores the intended URL in the PHP session (`url.intended`) for GET requests, so PHP's `redirect()->intended()` returns the user after login. Without writes, the URL goes in `?redirect=`.

## Optional user

For pages guests may see, chain `.optional()` and take `Option<Authenticated<User>>`. Guests get `None`, also with `OXIDIZE_LOGIN_URL` set:

```rust
route
    .get("/", home::show)
    .middleware(Authenticate::via::<PhpAuth<User>>().optional());

pub async fn show(user: Option<Authenticated<User>>) -> String {
    match user {
        Some(Authenticated(user)) => format!("Hello, {}", user.name),
        None => "Hello, guest".to_owned(),
    }
}
```

`.or::<G>()` tries another `RequestGuard` for the same user type when `PhpAuth` finds no PHP login. Without the middleware, call the guard yourself: `auth.user(&mut request).await?` with `Inject<PhpAuth<User>>` and `mut request: Request` (import `laravel::auth::RequestGuard`) gives an `Option<User>`.

## How PhpAuth decides

It mirrors PHP's `SessionGuard::user()`: the `login_web_*` key in the PHP session, then the remember-me cookie (`remember_web_*`, checked against the user's `remember_token` and password), then, like PHP's `AuthenticateSession` middleware, the password fingerprint in the session. A password change in PHP logs the user out of Rust too. Turn that last check off only if the PHP app doesn't use `AuthenticateSession`: `OXIDIZE_AUTHENTICATE_SESSION=false`.

Rust doesn't write a new PHP session when it accepts a remember-me cookie. The next PHP request does that.

## Password confirmation

For a PHP route with the `password.confirm` middleware, add `PhpRequirePassword` after the guard:

```rust
use oxidize_laravel::PhpRequirePassword;

route
    .get("/billing", billing::show)
    .middleware(Authenticate::via::<PhpAuth<User>>())
    .middleware(PhpRequirePassword::new());
```

It reads the time of the confirmation from the PHP session and compares it with PHP's `auth.password_timeout`. `.timeout(Duration::from_secs(900))` is `password.confirm:,900`. Set `OXIDIZE_CONFIRM_PASSWORD_URL` in the Rust app to the PHP page that asks for the password (`/user/confirm-password` with Fortify) to redirect browsers. JSON requests, and everyone without that setting, get a 423. Don't use Laravel Rust's own `RequirePassword`: it reads the Rust session.

## Two-factor login

It stays in PHP. With Fortify, a user who has entered only their password is a guest in PHP, and so in Rust, until PHP accepts the code. Don't enable Laravel Rust's own two-factor login for these users.

## CSRF for forms rendered by PHP

The Rust app's own `PreventRequestForgery` checks the Rust session's token and rejects PHP tokens. On routes PHP pages post to, use `PhpCsrf` and skip the Rust check:

```rust
use laravel::http::middleware::PreventRequestForgery;
use oxidize_laravel::PhpCsrf;

route
    .post("/quote", quotes::store)
    .without_middleware::<PreventRequestForgery>()
    .middleware(PhpCsrf)
    .middleware(Authenticate::via::<PhpAuth<User>>());
```

`PhpCsrf` accepts `_token` in the form body, `X-CSRF-TOKEN`, or `X-XSRF-TOKEN` (the encrypted `XSRF-TOKEN` cookie Axios sends), compared in constant time with the PHP session's `_token`. A mismatch is a 419, like PHP, so the PHP frontend's handling still applies. The Rust app's own `PreventRequestForgery` answers 403 instead since Laravel Rust 0.3. Unlike PHP, it doesn't accept `Sec-Fetch-Site: same-origin` without a token.

In Blade, keep using `@csrf` or `<meta name="csrf-token">`. Nothing changes on the PHP side.

## Sanctum API tokens

Tokens the PHP app issues with `createToken()` work on Rust routes. Register the provider next to the others, then protect routes with `PhpSanctum`:

```rust
providers.add(oxidize_laravel::PhpSanctumServiceProvider::<User>::new());

use oxidize_laravel::{PhpAbilities, PhpAccessToken, PhpSanctum};

route.middleware(Authenticate::via::<PhpSanctum<User>>()).group(|route| {
    route.get("/orders", orders::index).middleware(PhpAbilities::all(["orders:read"]));
});

pub async fn store(Authenticated(user): Authenticated<User>, token: PhpAccessToken) -> laravel::Result<Response> {
    laravel::abort_unless(token.can("orders:create"), 403)?;
    // ...
}
```

`PhpSanctum` checks, in Sanctum's order, a user logged in to the PHP session through `sanctum.guard` (a transient token that may do everything), then the bearer token in `personal_access_tokens`: its owner type, `sanctum.expiration` and `expires_at`. `PhpAbilities::all([..])` and `::any([..])` are the `abilities:` and `ability:` middleware (403). They and `PhpAccessToken` use what the guard authenticated with, so a session user who also sends a bearer token gets the transient token. Put them behind `PhpSanctum`. Rust doesn't update `last_used_at` unless `OXIDIZE_SANCTUM_LAST_USED=true`. Issue and revoke tokens in PHP. Don't add Laravel Rust's own tokens (`auth.tokens()`, `auth::tokens_table!()`): their table is also named `personal_access_tokens`, with other columns.

## Not supported

- Sanctum's `authenticateAccessTokensUsing()` and `getAccessTokenFromRequestUsing()` callbacks, and custom token models.
- Logging users in or out from Rust. Link to the PHP routes.

## Testing

In Rust feature tests, send PHP cookies raw with `.header("cookie", ...)`. The request builder's `.cookie(name, value)` encrypts with the Rust app's key the way the Rust app's cookies are encrypted, which isn't a PHP cookie. End-to-end, log in through the PHP app under `php artisan oxidize:dev` and request the Rust route on the same URL. `/oxidize/whoami` shows what Rust sees.
