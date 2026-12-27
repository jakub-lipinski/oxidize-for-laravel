# Level 2: Integration

Level 1 left you with a Rust app in `./rust` that reads your PHP sessions. This guide covers what Rust can use from the PHP app: its configuration, sessions, logged-in users, CSRF tokens, database tables, queues, AI conversations and translations.

## Configuration: the manifest

`php artisan oxidize:manifest` writes `rust/oxidize.json` with your PHP app's resolved settings: what `config()` returns, so cached config, config files and `env()` defaults all count. It holds the app name and cipher, the session driver, cookie, table, connection, lifetime, encryption, domain and SameSite setting, the Redis connections and prefixes, the cache prefix, the default auth guard and users table, how long a password confirmation lasts, Sanctum's settings when it's installed, where `laravel/ai` keeps its conversations, the queue connections, the Laravel version, and a hash of all of it.

The manifest never holds a secret. The Rust app reads secrets from the same environment variables your PHP app uses:

| Secret | Variable |
| --- | --- |
| Encryption key | `APP_KEY` |
| Previous keys during a rotation | `APP_PREVIOUS_KEYS` |
| Redis password | `REDIS_PASSWORD` |
| Database password | `DB_PASSWORD`, or inside the Rust app's `DATABASE_URL` |

In development, `oxidize:install` copies `APP_KEY` into `rust/.env`, which Git ignores. In production, give both processes the same values from your secret store.

The Composer hook that `oxidize:install` adds regenerates the manifest after every `composer install`, `update` and `dump-autoload`, and `oxidize:dev` regenerates it on start. When you change a PHP setting, regenerate it and restart the Rust app:

```sh
php artisan oxidize:manifest
php artisan oxidize:manifest --check   # exits with 1 when the file is stale, for CI
```

Oxidize looks for the manifest at `OXIDIZE_MANIFEST`, then at `oxidize.json` in the Rust app's directory. `rust/oxidize.json` is ignored by Git because it holds environment-specific values such as paths. Generate it during each deploy.

### Settings only Oxidize reads

| Variable | Default | Effect |
| --- | --- | --- |
| `OXIDIZE_SESSION_WRITES` | `false` | Lets Rust change PHP sessions with `put`, `forget` and `flash`. |
| `OXIDIZE_SESSION_FAIL_CLOSED` | `false` | Answers 503 when the session store is unreachable, instead of treating the visitor as a guest. |
| `OXIDIZE_LOGIN_URL` | none | Sends browsers that `Authenticate` turns away on Rust routes to the PHP login page. |
| `OXIDIZE_CONFIRM_PASSWORD_URL` | none | Sends browsers that `PhpRequirePassword` turns away to the PHP page that asks for the password. |
| `OXIDIZE_AUTHENTICATE_SESSION` | `true` | Logs users out of Rust when their password changes, like PHP's `AuthenticateSession`. |
| `OXIDIZE_AI_WRITES` | `false` | Lets Rust add its turns to `laravel/ai` conversations. |
| `OXIDIZE_FRONT_DOOR` | none | Front-door mode: unmatched requests go to the PHP app at this URL. `oxidize:dev` sets it. |
| `OXIDIZE_REDIS_HOST`, `_PORT`, `_URL`, `_DB`, `OXIDIZE_SESSION_FILES` | manifest | Where the Rust process reaches PHP's Redis or session files, when that differs from the PHP process, for example in containers. |

### Upgrading from 0.1

Oxidize 0.1 read the PHP settings from `OXIDIZE_*` copies such as `OXIDIZE_SESSION_COOKIE`. They still work. Without a manifest, Oxidize reads them as before and logs a deprecation warning at boot. With a manifest, an `OXIDIZE_*` variable that copies a PHP setting still wins, and the warning names it. Run `php artisan oxidize:manifest`, check with `php artisan oxidize:doctor`, then delete the copies.

## Sessions

Take `PhpSession` in a handler to read the PHP session of the request:

```rust
use oxidize_laravel::PhpSession;

pub async fn cart(session: PhpSession) -> laravel::Result<Json<Value>> {
    let items = session.get::<Value>("cart.items")?;

    Ok(Json(json!({ "items": items })))
}
```

`get` takes dot notation and deserializes into any type. `has`, `value`, `csrf_token` and `user_id` cover the rest. Oxidize reads database, Redis, file and cookie sessions, in both PHP and JSON serialization, and with `SESSION_ENCRYPT`. Rust never creates or changes a PHP session unless you set `OXIDIZE_SESSION_WRITES=true`. A tampered or unreadable cookie is a guest, never an error.

## Authentication

`oxidize:install` registers `PhpAuthServiceProvider::<User>` for your default guard. Protect a route with `PhpAuth` and take the user:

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

`PhpAuth` mirrors PHP's `SessionGuard`: the user ID in the session first, then the remember-me cookie, then the password fingerprint check. For a page guests may see, use `Authenticate::via::<PhpAuth<User>>().optional()` and take `Option<Authenticated<User>>`. `.or::<G>()` adds another `RequestGuard` for the same user type. Outside the middleware, call `auth.user(&mut request)` with `Inject<PhpAuth<User>>`, as `/oxidize/whoami` does.

The Rust `User` model maps your PHP users table. The installer points it at the table from the manifest when it isn't `users`.

### Password confirmation and two-factor login

`PhpRequirePassword` is PHP's `password.confirm` middleware. It lets a request through when the user confirmed their password in the PHP app within `auth.password_timeout`. Add it after `PhpAuth`:

```rust
use oxidize_laravel::PhpRequirePassword;

route
    .get("/billing", billing::show)
    .middleware(Authenticate::via::<PhpAuth<User>>())
    .middleware(PhpRequirePassword::new());
```

Set `OXIDIZE_CONFIRM_PASSWORD_URL` to the PHP page that asks for the password, `/user/confirm-password` with Fortify, to send browsers there. JSON requests get PHP's 423, and so does everyone without that setting. `.timeout(Duration::from_secs(900))` sets another limit for one route. Laravel Rust's own `RequirePassword` reads the Rust session, so it never sees a confirmation made in PHP.

Two-factor login stays in PHP. With Fortify, a user who has entered only their password isn't logged in yet, so Rust sees a guest until PHP accepts the code.

## CSRF

A form rendered by PHP can post to a Rust route. `PhpCsrf` checks `_token`, `X-CSRF-TOKEN` or `X-XSRF-TOKEN` against the PHP session's token, and the route skips the Rust app's own CSRF check, which only knows Rust sessions:

```rust
use laravel::http::middleware::PreventRequestForgery;
use oxidize_laravel::PhpCsrf;

route
    .post("/quote", quotes::store)
    .without_middleware::<PreventRequestForgery>()
    .middleware(PhpCsrf);
```

## Sanctum

Sanctum's SPA authentication uses the PHP session, so `PhpAuth` already sees users who logged in through it. For API tokens, register `PhpSanctumServiceProvider` and protect routes with `PhpSanctum`. Tokens your PHP app issued with `createToken()` then work on Rust routes:

```rust
// src/app.rs
providers.add(oxidize_laravel::PhpSanctumServiceProvider::<User>::new());

// src/routes/api.rs
use oxidize_laravel::{PhpAbilities, PhpAccessToken, PhpSanctum};

route.middleware(Authenticate::via::<PhpSanctum<User>>()).group(|route| {
    route.get("/orders", orders::index).middleware(PhpAbilities::all(["orders:read"]));
    route.post("/orders", orders::store);
});

pub async fn store(Authenticated(user): Authenticated<User>, token: PhpAccessToken) -> laravel::Result<Json<Value>> {
    laravel::abort_unless(token.can("orders:create"), 403)?;
    // ...
}
```

`PhpSanctum` works like Sanctum's guard: a user logged in to the PHP session through `sanctum.guard` comes first and may do everything, then the `Authorization: Bearer` token is looked up in `personal_access_tokens`. A token must belong to your user model, be inside `sanctum.expiration` and before its own `expires_at`. `PhpAbilities::all` and `PhpAbilities::any` are Sanctum's `abilities` and `ability` middleware, with the same 403. Both they and `PhpAccessToken` use what the guard authenticated the request with, so a logged-in user whose request also carries a bearer token gets the transient token, as in PHP.

Sanctum updates `last_used_at` on every request. Rust leaves the table alone unless you set `OXIDIZE_SANCTUM_LAST_USED=true`. Callbacks set with `Sanctum::authenticateAccessTokensUsing()` and a custom token model don't apply to Rust routes.

Laravel Rust has API tokens of its own since 0.6. They live in a table that is also named `personal_access_tokens`, with other columns, so leave `auth.tokens()` and `auth::tokens_table!()` out of the Rust app and issue tokens in PHP. `php artisan oxidize:doctor` reports a clash.

## Cache

Take `Inject<PhpCache>` to read and write the PHP app's cache with the keys PHP uses:

```rust
use oxidize_laravel::PhpCache;

pub async fn index(cache: Inject<PhpCache>) -> laravel::Result<Json<Vec<String>>> {
    // The entry PHP reads with Cache::get('category-names')...
    let names: Vec<String> = cache
        .remember("category-names", Duration::from_secs(3600), async || {
            Ok(Category::query().get().await?.into_iter().map(|category| category.name).collect())
        })
        .await?;

    Ok(Json(names))
}
```

`get`, `put`, `add`, `increment`, `forget`, `has` and `remember` behave like PHP's `Cache` facade on your default store, and `cache.store("redis")` picks another one. Oxidize supports the `database` and `redis` stores, with PHP's prefixes and `serialize()` format, so `Cache::get('categories')` in PHP reads what Rust wrote. Values go through JSON on the Rust side, into any type with `Serialize` and `Deserialize`. Laravel Rust models don't derive `Deserialize`, so cache plain values or your own structs. An entry that holds a PHP object, such as an Eloquent model or a collection, can't become a Rust type either. Cache arrays (`->toArray()`) for entries both apps share, or read the raw value with `get_value`.

Nothing writes to the PHP cache unless your code calls a method that writes.

## Rate limits

`PhpThrottle` is PHP's `throttle` middleware on the PHP cache. It uses the same keys, counters and headers, so a client that sends 40 requests to PHP and 20 to Rust has used 60 of a shared limit:

```rust
use oxidize_laravel::{PhpLimit, PhpThrottle};

// Route::middleware('throttle:60,1')
route.get("/search", search::index).middleware(PhpThrottle::new(60, 1));

// RateLimiter::for('api', fn ($request) => Limit::perMinute(60)->by($request->user()?->id ?: $request->ip()));
route
    .get("/products", products::index)
    .middleware(PhpThrottle::named("api", PhpLimit::per_minute(60).by_user_or_ip()));
```

For a named limiter, repeat the limits your PHP `RateLimiter::for()` returns. The counters live in `cache.limiter`, or the default store, which must be `database` or `redis`. Both apps must agree on the client's IP address, so trust the same proxies in both. `PhpThrottle` counts each IPv6 address on its own, as PHP does. Laravel Rust's own `Throttle` counts a whole `/64` network as one client since 0.5, counts with another algorithm, and can't share a limit with PHP. Neither can PHP's `throttleWithRedis()`.

## Models

Generate Laravel Rust models from tables PHP's migrations created:

```sh
php artisan oxidize:import products categories
php artisan oxidize:import --all
php artisan oxidize:import --all --check   # exits with 1 when the models drifted from the schema
```

The command runs the Rust app's `laravel oxidize:import` in `rust/`, which you can also call there directly.

Files that already differ are reported and stay as they are; `--force` replaces them. With `--all`, models you wrote yourself, such as the starter `User`, are kept. IDs and the foreign keys that point to them are `u64` on every database. Fortify's `two_factor_secret` and `two_factor_recovery_codes` stay out of the user model's JSON, and an `ipAddress()` column on PostgreSQL becomes an `IpAddr`.

Declare the generated modules in `src/models/mod.rs`. The import runs inside the Rust app, so the app has to compile first. PHP owns the schema: never run `laravel migrate` against the shared database. Laravel Rust records migrations in a table named `migrations`, like PHP, so Rust migrations need their own database or schema.

## Queues

Send a job to PHP from Rust:

```rust
oxidize_laravel::to_php("orders.confirmation", json!({ "order_id": order.id }))
    .tries(3)
    .dispatch()
    .await?;
```

```php
// In AppServiceProvider::boot()
Oxidize::handle('orders.confirmation', SendOrderConfirmation::class);
```

PHP's own `queue:work` or Horizon runs it. In the other direction, PHP calls `Oxidize::toRust('search.reindex', $payload)` and the Rust app routes the name to a job with `providers.add(from_php::<ReindexProducts>("search.reindex"))`. Rust's worker runs `laravel queue:work oxidize`, which `oxidize:dev` starts for you. PHP stores these messages in the `oxidize_messages` table (or a Redis list with `OXIDIZE_RUST_QUEUE_DRIVER=redis`). `oxidize:install` offers to create the table, and `php artisan migrate` creates it too. Until it exists, the worker logs one warning and waits. The two apps never share a `jobs` or `failed_jobs` table: the Rust app's failed jobs go to `oxidize_failed_jobs`.

When the route you move already dispatches PHP jobs or broadcasts events, generate Rust builders for those classes instead of writing handlers:

```sh
php artisan oxidize:jobs "App\Jobs\SendWelcome" "App\Events\WalletBalanceUpdated"
```

```rust
SendWelcome::new(user.id, "Ada").delay(Duration::from_secs(30)).dispatch().await?;
WalletBalanceUpdated::new(42, 1500, -100, "entry_fee").dispatch().await?;
```

The PHP worker runs them as if PHP had dispatched them, with the class's own `$tries`, `$backoff`, queue and broadcast settings. Run the command again after changing a class, and `--check` in CI catches the drift. Classes whose dispatch runs PHP code, such as unique jobs or a `tries()` method, are refused with the reason.

## AI conversations

A streamed answer keeps a PHP-FPM worker busy until the model's last word, often for half a minute. In Rust the same chat is a small task, so a chat endpoint is a good first route to move. [The demo shop's benchmark](../examples/README.md#open-chats) measures the difference.

Laravel's AI SDKs for PHP and Rust both keep conversations in `agent_conversations` and `agent_conversation_messages`, but with different columns, so on a shared database only one of them can own the tables. Let it be PHP: leave `ai::tables!` out of the Rust app, and don't use its `RemembersConversations`. `php artisan oxidize:doctor` warns when both apps claim the tables. Turn on the `ai` feature of both crates in `rust/Cargo.toml`, and `PhpConversations` reads PHP's tables:

```rust
use laravel::ai::{self, Agent, Message};
use oxidize_laravel::PhpConversations;

pub async fn reply(
    Authenticated(user): Authenticated<User>,
    conversations: Inject<PhpConversations>,
    Params(id): Params<String>,
    Valid(input): Valid<Question>,
) -> laravel::Result<ai::Stream> {
    // A 404 when there is no such conversation or it's someone else's...
    let conversation = conversations.find(&id, user.id).await?;
    let mut messages = conversation.messages().await?;
    let prompt = Message::user(input.message);
    messages.push(prompt.clone());

    Ok(ShopAssistant
        .with_messages(messages)
        .stream()
        .vercel()
        .on_finish(async move |response| {
            conversation.record("App\\Ai\\Agents\\ShopAssistant", &prompt, &response).await
        }))
}
```

The Rust agent gets the last 100 messages with their tool calls and results, as PHP's would. `record` stores the turn in PHP's format under the PHP agent's class name, so `continueLastConversation()` and `continue($id)` go on from it. It needs `OXIDIZE_AI_WRITES=true`; without it, the Rust app only reads. `latest(user_id, class)` finds a user's last conversation with an agent, and `start(user_id, title)` begins a new one. PHP asks the model for a title, Rust uses the text you give it.

- Give a tool the same name in both apps, because the model sees the calls the other app made. In PHP the name is the `name()` method, or the class's base name.
- With `.vercel()` in Rust and `usingVercelDataProtocol()` in PHP, one frontend reads both streams. A tool's result differs: PHP sends its text, Rust sends `{ "kind": "json", "value": ... }`.
- Tool approvals stay in the app that asked for them. Rust leaves pending calls out of the history and refuses to `record` a response that waits for one.
- Rust stores finished turns only. A turn that failed, or whose client went away, isn't kept, and `on_finish` doesn't run for it. Add `.on_error(..)` to log the failure. PHP keeps the steps a failed turn finished, but Rust gets only the error.
- Attachments that PHP keeps as a provider's file ID or on S3 are left out, with a warning in the log. Files on a storage disk need a disk of the same name in the Rust app.

## Translations

Laravel Rust reads `lang/{locale}.json` with the English text as the key and its own plural forms. `oxidize:lang` writes those files from the PHP app's translations:

```sh
php artisan oxidize:lang            # every language in lang/
php artisan oxidize:lang pl de
php artisan oxidize:lang --check    # exits with 1 when a file is missing or stale, for CI
```

A line from `lang/pl.json` keeps its key. A line from a file such as `lang/pl/messages.php` gets the English line with the same key instead, so `__('messages.welcome')` in PHP is `lang::get!("Welcome back, :name!")` in Rust. Laravel's validation messages come along the same way. `trans_choice()` lines such as `:count file|:count files` become plural forms, checked against what PHP shows for each count; this part needs PHP's `intl` extension. Lines that only the Rust file has stay. The command lists what it couldn't convert, such as a line without an English counterpart. Restart the Rust app afterwards, as it reads the files at boot.

When PHP keeps the visitor's language in the session, read it in a middleware:

```rust
use laravel::http::{Next, Request, Response, middleware};
use laravel::lang;
use oxidize_laravel::PhpSession;

#[middleware]
pub async fn php_locale(mut request: Request, next: Next) -> laravel::Result<Response> {
    let session = PhpSession::of(&mut request).await?;
    if let Some(locale) = session.get::<String>("locale")? {
        lang::set_locale(locale);
    }

    Ok(next.run(request).await)
}
```

Next: [Level 3, production](level-3-production.md).
