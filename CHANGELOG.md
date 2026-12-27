# Changelog

The Composer package `jakub-lipinski/oxidize-for-laravel` and the crate `oxidize-laravel` are released together with the same version number.

## 0.8.0 (2026-12-27)

Oxidize now runs on Laravel Rust 0.7, which `laravel new --rust` installs since today. Routes that ask for the password again can move to Rust, and the doctor and the model import know the tables of Sanctum and Fortify better. Rust apps on Laravel Rust 0.5 can stay on Oxidize 0.7.

### Added

- `PhpRequirePassword`, PHP's `password.confirm` middleware for Rust routes. A user who confirmed their password in the PHP app doesn't have to do it again in Rust, for as long as `auth.password_timeout` allows. Browsers go to the PHP page in `OXIDIZE_CONFIRM_PASSWORD_URL` and JSON requests get PHP's 423.
- `php artisan oxidize:doctor` reports a clash over `personal_access_tokens`. Laravel Rust has its own API tokens since 0.6, in a table with Sanctum's name and other columns.

### Changed

- Requires `laravel-rust` 0.7. Oxidize's own API is unchanged, and `oxidize:install` works with new 0.7 apps. Follow the framework's upgrade guides for 0.6 and 0.7 for your own code.
- The manifest holds `auth.password_timeout`, so `oxidize:manifest --check` reports older files as stale. `composer update` rewrites the file.
- `oxidize:import` leaves Fortify's `two_factor_secret` and `two_factor_recovery_codes` out of a user model's JSON. `--check` reports user models imported earlier.
- `oxidize:import` names the fields for columns such as `load_sum`, `fill` or `factory` with `_field` at the end, because Laravel Rust's models have methods with those names.
- Laravel Rust 0.6 changed the singular of some English words, so `oxidize:import` can pick another file name for a table: `media` is now `medium.rs`. Rename the old file and its module, or keep it and leave the new one out.

### Fixed

- `oxidize:import` on PostgreSQL gave `ipAddress()` columns the type `String`, and reading such a row failed. They are now `IpAddr`. `timeTz()` columns are now `Time`.

## 0.7.1 (2026-12-24)

Fixes for `oxidize:dev`, `oxidize:import` and `oxidize:install`, all found while building a demo app with Oxidize. The largest one: file uploads now reach PHP when Rust is the front door.

### Fixed

- File uploads through the front door (`oxidize:dev`). A form with a file reached PHP without its body, so PHP reported a missing file or Rust answered 502. The front door now streams every body to PHP as the browser sent it, up to any size PHP allows. A form with a file and `_method=PUT` arrives as the `POST` it was, because PHP reads uploads only from those. JSON that Rust can't parse reaches PHP too, instead of a 400 from Rust. Proxies in production were never affected.
- `oxidize:dev` with a Herd site on HTTPS. PHP built links and asset URLs with `https://127.0.0.1:8000`, so the page opened without its styles and scripts. In the `local` environment, the PHP package now takes the scheme from the front door, on requests from this machine only.
- `oxidize:import` on SQLite and PostgreSQL gave IDs the type `i64`, while the `User` of a new Laravel Rust app has a `u64` ID, so a model with a `user_id` didn't compile. Primary keys and the foreign keys that point to them are now `u64`, as they already were on MySQL. After upgrading, `--check` reports models imported earlier on those databases. Import them again with `--force`, or keep them as they are.
- `oxidize:import` generated models that didn't compile for tables with a number in `created_at`, such as Laravel's `jobs`. Laravel Rust fills a field with that name with a timestamp, so the field is now `created_at_field`.
- `oxidize:import` wrote nothing when a single file differed. It now writes the missing models and reports the ones that differ. With `--all`, a model you wrote yourself, such as the new app's `User`, stays as it is and doesn't count as a difference.
- `oxidize:install` left two tests of the Laravel Rust starter app behind, for routes that PHP serves, so `cargo test` failed in a new app. It now removes them with the routes.

## 0.7.0 (2026-12-22)

Oxidize now runs on Laravel Rust 0.5, which brings an AI SDK and translations. A chat that started with `laravel/ai` in PHP can go on in Rust and back again, in one history. Rust apps on Laravel Rust 0.4 can stay on Oxidize 0.6.

### Added

- `PhpConversations`, behind the new `ai` feature of the crate. It reads the conversations PHP's `laravel/ai` stores and turns them into messages for a Rust agent, tool calls and results included. With `OXIDIZE_AI_WRITES=true`, `record` stores Rust's turns the way PHP does, so PHP's agent continues from them. `find` answers 404 for another user's conversation. The formats are checked against rows that `laravel/ai` 1.7 wrote.
- `php artisan oxidize:lang` copies the PHP app's translations into `rust/lang/{locale}.json`: JSON files, group files such as `lang/pl/messages.php`, Laravel's validation messages, and `trans_choice()` lines as Laravel Rust's plural forms. `--check` fails in CI when they are stale.
- `php artisan oxidize:doctor` warns when both AI SDKs claim the `agent_conversations` tables, which they name alike but build with different columns.
- A shop assistant in the demo. PHP or Rust answers, and you can switch in the middle of a conversation. It runs on a small stand-in for a language model, so it needs no API key.
- `scripts/benchmark-chat.mjs` measures how many streaming chats each app keeps open. The results are in the demo guide.
- A guide to [Laravel Cloud](docs/laravel-cloud.md): two Cloud applications from one repository, their settings, and the Cloudflare Worker that splits the paths.
- An `oxidize-ai` skill for coding assistants, for moving a chat endpoint to Rust.

### Changed

- Requires `laravel-rust` 0.5. Oxidize's own API is unchanged, and `oxidize:install` works with new 0.5 apps.
- Laravel Rust's own `Throttle` now counts a whole IPv6 `/64` network as one client. `PhpThrottle` still counts single addresses, because it shares its counters with PHP.

### Fixed

- Laravel Rust 0.5 runs a query again when the database connection drops, even when the server had already done the work. `to_php()`, the `oxidize:jobs` builders and `PhpCache`'s `add` and `increment` now write at most once, so a lost connection can't queue a PHP job twice or count a request twice.
- Redis over TLS. Oxidize ignored `scheme` and hosts such as `tls://cache.example.com` from `config/database.php` unless the connection had a URL, so Rust couldn't read sessions from a Redis that accepts only TLS, as on Laravel Cloud. `oxidize:install` and `oxidize:deploy` now write `rediss://` into `rust/.env` too.
- Requires `serde_json` 1.0.157 or later. Earlier versions overflow the stack on crafted JSON ([RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650)), and Oxidize reads JSON from sessions, the cache and queues.

## 0.6.1 (2026-12-19)

A Sanctum fix: a request with both a PHP login and a bearer token now gets one identity in Rust, the session's, as in Laravel Sanctum. Thanks to @keithgulbro, who found and fixed it in #5.

### Fixed

- `PhpAccessToken` and `PhpAbilities` follow `PhpSanctum`. The guard took the PHP session first, as Sanctum does, but the extractor and the middleware read the bearer token first. A logged-in user whose request also carried a limited token got a 403 from `PhpAbilities` that PHP wouldn't give, handlers saw that token instead of the session's transient token, and `last_used_at` moved on a token nobody authenticated with. They now use the token `PhpSanctum` authenticated the request with, a remember-me login included. A session whose user is gone still can't lift a bearer token's limits. Contributed by @keithgulbro in #5.
- `PhpAbilities` placed without `PhpSanctum` in front, against the docs, lets a bearer token decide before the PHP session, since nothing checked that the session's user still exists or kept their password.

## 0.6.0 (2026-12-16)

Oxidize now runs on Laravel Rust 0.4, which `laravel new --rust` installs since today. `PhpAuth` also works with the framework's new optional and fallback guards. Rust apps on Laravel Rust 0.3 can stay on Oxidize 0.5.

### Changed

- Requires `laravel-rust` 0.4. Follow the framework's upgrade guide for your own code: validation choices go in brackets, `laravel::str::Ulid` is a lowercase type of its own, and models have a `load_where` method.
- `PhpAuth` and `PhpSanctum` take `&mut Request`, as Laravel Rust 0.4's `RequestGuard::user` does. The framework's upgrade guide doesn't mention this. Code that calls the guard directly changes from `auth.user(&request)` to `auth.user(&mut request)`, with `mut request: Request` in the handler, as in the `/oxidize/whoami` route that `oxidize:install` adds. Routes protected by `Authenticate::via` need no change.
- `PhpAuth` answers a guest with no user instead of an error, so `Authenticate::via::<PhpAuth<User>>().optional()` and `.or::<G>()` work with it. With `OXIDIZE_LOGIN_URL` set, both used to send guests to the PHP login page. The redirect now applies to every browser request that `Authenticate` turns away, `PhpSanctum` routes included. JSON requests still get the 401.
- `oxidize:import` names the field for a `load_where` column `load_where_field`.

### Removed

- `PhpLoginRequired`. `PhpAuth` no longer returns it, so code that matched it after calling `auth.user(..)` can use the `Option<User>` as it is.

### Fixed

- `oxidize:install` on a new Rust app. `laravel new --rust` creates Laravel Rust 0.4 apps since 2026-12-16, and Oxidize 0.5 requires 0.3, so the installer added a crate that couldn't build with the app.

## 0.5.1 (2026-12-13)

Less to do by hand, from the first install to the production server. The installer creates the tables the queue bridge needs, and `oxidize:deploy` builds the Rust app for production and writes its Supervisor and systemd configs.

### Added

- `php artisan oxidize:deploy`, for the server's deploy script. It builds the release binary, sets `APP_ENV` and `APP_DEBUG` in `rust/.env` to the PHP app's values (a new Laravel Rust app starts with `APP_DEBUG=true`), and writes `rust/deploy/supervisor.conf` and two systemd units, which run the Rust server and its `queue:work oxidize` worker with this server's paths. On a server without `rust/.env`, it writes the file from the PHP app's key, database and Redis settings, as `oxidize:install` does. `--name`, `--user` and `--skip-build` adjust it, and it prints the commands that add the files to Supervisor or systemd.
- `php artisan oxidize:import` runs the Rust app's `laravel oxidize:import` in `rust/` with the same arguments, so model generation starts from the PHP app like every other Oxidize command.
- `oxidize:install --migrate` creates the Oxidize tables without asking.
- A sixth gate script installs in the order the README gives, with no `migrate` before `oxidize:install`, then runs `oxidize:deploy` and the generated Supervisor config: the server answers, comes back after a kill, and the worker takes a message from PHP. On Linux CI it also starts the systemd units.

### Changed

- `oxidize:install` asks whether to create `oxidize_messages` and `oxidize_failed_jobs`, before the slow build, and runs only the package's own migration. Until now it never created them, so an app migrated before `composer require` had no tables. With `--no-interaction` it skips them and says how to add them.
- `oxidize:install` ends with the commands for production: `oxidize:deploy` and `oxidize:proxy`.
- `oxidize:doctor` reports a missing `oxidize_messages` table as skipped instead of failed, since only `Oxidize::toRust()` needs it.

### Fixed

- The Rust worker that `oxidize:dev` starts failed every few seconds with a database error while `oxidize_messages` didn't exist. It now logs one warning naming `php artisan migrate` and waits for the table.

## 0.5.0 (2026-12-10)

Oxidize now runs on Laravel Rust 0.3. Forms and API requests reach PHP through `oxidize:dev` again, and the generated Caddy and Traefik configs match Rust's new idle timeout. Rust apps on Laravel Rust 0.2 can stay on Oxidize 0.4.

### Changed

- Requires `laravel-rust` 0.3. Follow the framework's upgrade guide for your own code: `AnyConnection` and `AnyTransaction` are now `Connection` and `Transaction`, also in migrations.
- Front-door mode (`oxidize:dev`) registers a catch-all route next to its fallback. Laravel Rust 0.3 fallbacks answer only `GET` and `HEAD`, and the framework answers unmatched `/api` paths with a JSON 404 of its own, so forms posted to PHP and PHP's API routes would otherwise get a 404 from Rust. A `POST`, `PUT` or `DELETE` to `/` itself still can't reach PHP through the front door, and PHP now also serves the paths of files in the Rust app's `public/`.
- `oxidize:proxy` leaves the front door's catch-all route to PHP.
- `oxidize:proxy caddy` and `oxidize:proxy traefik` close idle connections to Rust after 60 seconds. Laravel Rust 0.3 closes them after 75 (`SERVER_IDLE_TIMEOUT`), while Caddy keeps them for two minutes and Traefik for 90 seconds by default, so a request could go out on a connection Rust was closing and get a 502. Nginx's default of 60 seconds was already shorter. Regenerate your config. The demo's Caddyfile and the Caddy recipe in `docs/routing.md` have the same setting.
- `PhpCsrf` keeps answering a token mismatch with PHP's 419. The Rust app's own `PreventRequestForgery` answers 403 since Laravel Rust 0.3, and the troubleshooting skill now covers both.

## 0.4.0 (2026-12-06)

Rust can now queue the jobs and broadcast events a PHP app already has, take the same cache locks as PHP, and show its jobs in Horizon. Thanks to @AbdullahGhanem, who proposed all three in #1 and contributed the locks and Horizon support.

### Added

- Cache locks shared with PHP. `PhpCache::lock(name, duration)` and `restore_lock(name, owner)`, on any store, return a `PhpLock` with `acquire`, `release` (only for its owner) and `force_release`, the same locks PHP's `Cache::lock()` and `restoreLock()` take: a lock one app holds blocks the other. On Redis they use the store's `lock_connection` (`default` in a new app, not `cache`), on the database its `lock_table` and `lock_timeout`. Contributed by @AbdullahGhanem in #2.
- The manifest lists each cache store's `lock_connection`, `lock_table` and `lock_timeout`, and every Redis connection a cache store or its locks use.
- A fixture of what `Cache::lock()` writes on both stores, and the end-to-end run checks both ways that a lock held by one app can't be taken or released by the other without its owner.
- Rust pushes show up in Laravel Horizon. When the PHP app runs Horizon and `to_php` uses the redis queue, the payload carries Horizon's `type`, `tags`, `silenced` and `pushedAt`, and the job is written to `recent_jobs`, `pending_jobs` and its hash on Horizon's connection before the push, as Horizon's `RedisQueue` does. Horizon's dashboard lists the job as pending, and its worker events mark it completed or failed. The manifest describes Horizon (`horizon.prefix`, `horizon.use`, `horizon.trim.pending`, and whether `HandleRustMessage` is silenced); without it, `OXIDIZE_HORIZON_PREFIX` and `OXIDIZE_HORIZON_CONNECTION` turn it on, and an empty `OXIDIZE_HORIZON_PREFIX` turns it off. Without Horizon the payload is unchanged. Contributed by @AbdullahGhanem in #3.
- A fixture generated by PHP with Horizon installed, `fixtures/queue/horizon.json`, and an end-to-end run where Horizon lists Rust's jobs as pending and then completed or failed.
- Existing PHP jobs and broadcast events, queued from Rust. `php artisan oxidize:jobs "App\Jobs\SendWelcome" "App\Events\OrderShipped"` writes a Rust builder for each class into the Rust app's `src/php_jobs/`, and `SendWelcome::new(user_id, ...).delay(..).dispatch()` queues the job on the PHP queue as `dispatch(new SendWelcome(...))` would, with `CallQueuedHandler@call` and the serialized object, so the PHP worker runs the class's own `handle()`. Broadcast events are wrapped in `BroadcastEvent` as `broadcast(...)` does, with `.to_others(socket_id)`. The command runs the class through Laravel's own dispatcher, so `$tries`, `$backoff`, `$timeout`, queue attributes and routes and `broadcastQueue` come from PHP. Parameters may be `int`, `float`, `string`, `bool`, `array`, enums and models (sent as PHP's `ModelIdentifier`). Classes whose dispatch runs PHP code are refused with the reason: constructors with code, `tries()` and similar methods, unique, encrypted and debounced jobs. `--check` reports a class that changed since its builder was generated. With Horizon, the payload carries the right `type` and the models' tags. Proposed by @AbdullahGhanem in #1.
- `PhpJob` and `PhpArg` in the crate's `queue` module, which the generated builders use.
- Fixtures of a job and a broadcast event queued by PHP on both queues, with and without Horizon, which Rust rebuilds byte for byte, and an end-to-end run where PHP's worker runs a job and a broadcast queued from Rust.

## 0.3.0 (2026-12-04)

Oxidize now works with Laravel Rust 0.2, shares more of the PHP app's state with Rust, and lets you check a route on real traffic before you move it.

### Added

- Sanctum API tokens in Rust. `PhpSanctumServiceProvider::<User>` registers the `PhpSanctum` guard, which works like Sanctum's: a user logged in to the PHP session through `sanctum.guard` first, then the bearer token from `personal_access_tokens`, checked for its owner type, `sanctum.expiration` and `expires_at`. Handlers take `PhpAccessToken` to check abilities, and `PhpAbilities::all` and `::any` are Sanctum's `abilities` and `ability` middleware. `last_used_at` is updated only with `OXIDIZE_SANCTUM_LAST_USED=true`.
- `PhpCache` reads and writes the PHP app's `database` and `redis` cache stores with PHP's keys, prefixes and `serialize()` format: `get`, `put`, `add`, `increment`, `forget`, `has` and `remember`, on the default store or any other by name.
- `PhpThrottle`, PHP's `throttle` middleware on the PHP cache: `PhpThrottle::new(60, 1)` for `throttle:60,1`, `.prefix(..)`, and `PhpThrottle::named("api", PhpLimit::per_minute(60).by_user_or_ip())` for a limiter defined with `RateLimiter::for()`. Both apps count against the same keys, with the same headers and 429 response.
- The `oxidize.shadow` middleware for PHP routes. PHP keeps answering, and after each response a copy of the `GET` request goes to Rust with the client's cookies and a signed `X-Oxidize-Shadow` header. The answers are compared by status, redirect target, JSON value by value (with ignored paths) or body. `php artisan oxidize:shadow` lists the results per route and exits with 1 while any route differs, and the `ShadowCompared` event carries each result. Rust doesn't count signed copies against rate limits, save session changes or touch `last_used_at`, and `shadow::is_shadow()` lets handlers skip other side effects.
- `oxidize:doctor` checks that both apps use the same cache store, rate limiter store and prefix.
- The manifest describes the database and redis cache stores, `cache.limiter`, the app timezone, and the morph class personal access tokens belong to.
- A skill for the cache and rate limits, so there are eight skills. The auth skill covers Sanctum tokens, and the skill for moving routes compares both answers with `oxidize.shadow`.
- Fixtures generated by PHP for the cache stores, `ThrottleRequests` and Sanctum tokens, and an end-to-end run where PHP and Rust share a cache entry, a rate limit and a token over the database and Redis.

### Changed

- Oxidize now requires laravel-rust 0.2. Laravel Rust 0.2 is a new minor version, so an app created with `laravel new --rust` today can't use a crate built on 0.1, and 0.1 apps need Oxidize 0.2.
- Without a manifest, the PHP cache settings come only from `OXIDIZE_CACHE_STORE` and the other `OXIDIZE_` names, since `CACHE_STORE` in the Rust environment describes the Rust app's own cache.

## 0.2.1 (2026-12-03)

Coding assistants now get instructions for Oxidize, in the PHP app and in the Rust app.

### Added

- A guideline and seven Agent Skills in `resources/boost/`: moving a route to Rust, PHP login and CSRF, PHP sessions, the queue bridge, the shared database, running and deploying both apps, and troubleshooting. Laravel Boost finds them like any other package's, so `php artisan boost:install` adds them to the PHP app for Claude Code, Codex, Cursor and other assistants.
- `php artisan oxidize:install` copies the skills into `rust/.agents/skills/`, next to the Laravel Rust skills, and adds the guideline to `rust/AGENTS.md` between `<!-- oxidize:start -->` and `<!-- oxidize:end -->`. Running it again after an update refreshes both.
- [Coding assistants](docs/coding-assistants.md) in the docs, with the skill list and setup without Boost.

### Fixed

- `oxidize:install` now removes the 404 fallback of apps created with Laravel Rust 0.1.5, which chains it with `.without_middleware()`. The fallback stayed in place and hid the front door, so `oxidize:dev` answered every PHP page with a Rust 404.
- With laravel-rust 0.1.5, serde_json no longer kept numbers as written, and its default parser read some floats one step off (`1.0e+25` as `9.999999999999999e+24`). The crate now enables serde_json's `float_roundtrip`, so floats from JSON sessions and queue messages match PHP's `json_decode()`.

### Changed

- Oxidize now builds and is tested against laravel-rust 0.1.5. 0.1.4 still works.

## 0.2.0 (2026-12-02)

If you know Laravel, you can now set up Oxidize without wiring the Rust side by hand.

### Added

- `php artisan oxidize:install` checks for Rust 1.99+ and the Laravel Rust CLI, creates the Rust app in `./rust` with the official `laravel new --rust`, adds the crate with the right database feature, registers the providers, adds `/oxidize/health` and `/oxidize/whoami`, and connects `rust/.env` to the PHP app. It asks only what it can't detect and is safe to run again; `--force` regenerates the scaffolding.
- `php artisan oxidize:manifest` writes the PHP app's resolved configuration to `rust/oxidize.json` without secrets. The Rust app reads it at boot, and reads `APP_KEY`, `APP_PREVIOUS_KEYS` and `REDIS_PASSWORD` under the PHP app's own variable names. A Composer `post-autoload-dump` hook keeps it current, and `--check` reports a stale file.
- `php artisan oxidize:dev` runs `php artisan serve` (or the app's Herd site) and `laravel dev` behind one URL, with `[php]` and `[rust]` log prefixes and a clean stop on Ctrl+C.
- Front-door mode in the crate (`OXIDIZE_FRONT_DOOR`): Rust serves its own routes and streams every other request to PHP with the method, headers, cookies and body intact, including redirects and WebSocket upgrades. It's meant for development.
- `php artisan oxidize:proxy nginx|caddy|traefik` generates proxy rules from `laravel route:list --json`, covering parameters, optional and wildcard segments, trailing slashes and domains. It prints the config, or writes `--output` after showing a diff.
- `php artisan oxidize:doctor` checks the PHP app, the toolchain and provider, the manifest, the database, a real session round trip, the auth and queue bridges, the proxy and version lockstep, with a fix for each failure. `--fix` regenerates the manifest, registers a missing provider and writes proxy configs to files.
- `GET /_oxidize/probe` in the crate, signed with the PHP `APP_KEY`, which the doctor uses to check the running Rust app.
- Documentation in three levels: a first endpoint, integration, and production.
- Gate scripts in `scripts/gates/` that test each feature on a fresh Laravel 13 app, run in CI on Linux (SQLite, MySQL and PostgreSQL, database and Redis sessions, all five gates), macOS (SQLite, gates 1, 2, 3 and 5) and Windows (SQLite, the manifest gate). On the Windows runner, the official `laravel new --rust` fails with "the application has no binary" before Oxidize runs, so the installer isn't verified on Windows yet.

### Changed

- Oxidize now builds against laravel-rust 0.1.4.
- The Rust `oxidize:doctor` also reports a stale manifest and deprecated variables.

### Deprecated

- Configuring the PHP settings through `OXIDIZE_*` copies such as `OXIDIZE_SESSION_COOKIE`. They still work and override the manifest, with a warning at boot. Variables that only Oxidize reads, such as `OXIDIZE_SESSION_WRITES` and `OXIDIZE_LOGIN_URL`, are not deprecated.

## 0.1.0 (2026-12-01)

The first release: shared sessions, authentication and CSRF, a two-way queue bridge, model import, diagnostics, and a runnable demo shop.
