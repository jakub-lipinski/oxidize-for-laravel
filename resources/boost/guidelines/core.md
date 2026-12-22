## Oxidize for Laravel

This project runs two applications on one domain, database and Redis: a Laravel PHP app and a Laravel Rust app, by default in `rust/` inside the PHP app. The Rust app serves only the routes defined in its router. Every other request belongs to PHP.

- The PHP app owns the shared schema, sessions and its own `jobs` and `failed_jobs` tables. Never run `laravel migrate`, `migrate:fresh` or `db:seed` in the Rust app against the shared database.
- Rust reads PHP sessions, logins, Sanctum tokens and CSRF tokens with the `oxidize-laravel` crate. It changes a PHP session only when `OXIDIZE_SESSION_WRITES=true`. The PHP cache and PHP rate limits are shared through `PhpCache` and `PhpThrottle`; Laravel Rust's own cache and `Throttle` are separate from PHP's.
- Conversations of `laravel/ai` stay in PHP's tables. Rust reads them, and with `OXIDIZE_AI_WRITES=true` adds to them, through `PhpConversations`. Don't create Laravel Rust's own conversation tables on the shared database.
- PHP settings reach Rust through `rust/oxidize.json`, written by `php artisan oxidize:manifest`. Don't copy them into `OXIDIZE_*` variables. Secrets (`APP_KEY`, `APP_PREVIOUS_KEYS`, `REDIS_PASSWORD`) stay in the environment under the PHP names, and both apps need the same `APP_KEY`.
- Run both apps behind one URL with `php artisan oxidize:dev`. When something doesn't line up, run `php artisan oxidize:doctor` and apply the fix it prints.
- The Composer package `jakub-lipinski/oxidize-for-laravel` and the crate `oxidize-laravel` are released together and must share a minor version.
- Laravel Rust APIs differ from Laravel PHP. In the Rust app, use its own `writing-laravel-rust-apps` skill to find the version-matched framework docs before writing code.
- Version-matched Oxidize docs are in the PHP app's `vendor/jakub-lipinski/oxidize-for-laravel/docs/`, and the crate's API in its source under `~/.cargo/registry/src/*/oxidize-laravel-*/`.
- Use the `oxidize-*` skills when moving routes, reading sessions or users, using the PHP cache or rate limits, sending queue messages between the apps, importing models, moving AI chats, running or deploying both apps, and diagnosing problems.
