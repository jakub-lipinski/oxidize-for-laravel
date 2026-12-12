# Level 1: Your first Rust endpoint

This guide takes an existing Laravel app to a working Rust endpoint that knows who is logged in. You run three commands. Oxidize creates the Rust app, connects it to your PHP app, and starts both behind one URL.

## Before you start

You need:

- A Laravel 11, 12 or 13 app on PHP 8.2 or later, using SQLite, MySQL, MariaDB or PostgreSQL.
- Rust 1.99 or later, from [rustup](https://rustup.rs).
- The [Laravel Rust CLI](https://laravel.com/rust/docs/installation). On macOS and Linux, run `curl -fsSL https://laravel.com/install.sh | sh`. Laravel Herd and the Composer installer also ship a `laravel` command, so check that `laravel --version` prints `Laravel CLI`.
- Node.js, which the Laravel Rust app uses for its frontend.

Oxidize never installs these tools. If one is missing, `oxidize:install` stops and prints the install command for your operating system.

## Install

In your PHP app:

```sh
composer require jakub-lipinski/oxidize-for-laravel
php artisan oxidize:install
php artisan oxidize:dev
```

`oxidize:install` does the setup you would otherwise do by hand:

- Creates a Laravel Rust app in `./rust` with the official `laravel new --rust`, so it keeps the framework's AGENTS.md, skills and version-matched docs.
- Adds the `oxidize-laravel` crate with the feature for your database, and registers `OxidizeServiceProvider` and `PhpAuthServiceProvider` in `rust/src/app.rs`.
- Adds two routes, `/oxidize/health` and `/oxidize/whoami`.
- Points `rust/.env` at your database and your `APP_KEY`, and gives Rust its own session cookie, an in-memory cache and a `sync` queue, so it never writes into PHP's tables.
- Writes `rust/oxidize.json`, the manifest of your PHP settings, and adds a Composer hook that rewrites it after every `composer install`.
- Adds the Oxidize [skills for coding assistants](coding-assistants.md) to `rust/.agents/skills/` and an Oxidize section to `rust/AGENTS.md`.
- Asks to create two tables in your database, `oxidize_messages` and `oxidize_failed_jobs`, which messages from PHP to Rust need (see [queues](level-2-integration.md#queues)). It runs only the package's own migration, never other pending ones.
- Runs `cargo build` and a quick `oxidize:doctor`.

Running it again changes nothing. Use `--force` to regenerate the scaffolded files and the Rust `.env` settings.

A typical app gets one question, about the tables, asked before the build so the rest runs on its own. It asks more only when it can't detect the answer: a custom encrypter, a users table it can't find, or an unsupported session driver. With `--no-interaction` it uses the defaults and skips the tables; `--migrate` creates them without asking.

## Run both apps

`php artisan oxidize:dev` starts `php artisan serve` (or uses your Herd site) and `laravel dev`, then prints one URL:

```text
   INFO  Open http://127.0.0.1:8000

  Rust routes are served by Rust; everything else comes from PHP at http://127.0.0.1:8100.
  Press Ctrl+C to stop both apps.
```

Every route defined in the Rust app is served by Rust. Every other request goes to your PHP app, so the whole site works on that URL. Logs from both apps appear together, prefixed with `[php]` and `[rust]`. Ctrl+C stops everything.

## Check that it works

Open `/oxidize/health` on that URL:

```json
{"status":"ok","runtime":"rust","oxidize":"0.5.1"}
```

Log in through your PHP app on the same URL, then open `/oxidize/whoami`:

```json
{"runtime":"rust","user":{"id":1,"name":"Ada Lovelace"},"session":"shared"}
```

Rust read the PHP session and found the same user. Log out in PHP and `user` becomes `null`.

## Add your own route

The two routes live in `rust/src/http/handlers/oxidize.rs` and are registered in `rust/src/routes/web.rs`. Add a route next to them:

```rust
route.get("/hello", async || "Hello from Rust");
```

`laravel dev` rebuilds the Rust app when you save. Open `/hello` on the same URL and Rust answers it. Remove the route and PHP serves `/hello` again. The Rust router is the only list of routes that move: there is nothing to register on the PHP side.

## When something is wrong

```sh
php artisan oxidize:doctor
```

The doctor checks both apps and prints the exact fix for each problem. See [Level 3](level-3-production.md#check-everything-with-the-doctor).

## Work with a coding assistant

If you use Claude Code, Codex, Cursor or another coding assistant, run `php artisan boost:install` with [Laravel Boost](https://laravel.com/docs/boost) and select Oxidize, so the assistant also gets the skills in the PHP app. See [Coding assistants](coding-assistants.md).

Next: [Level 2, integration](level-2-integration.md), for sessions, authentication, CSRF, models and queues.
