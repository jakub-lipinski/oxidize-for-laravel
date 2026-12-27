<p align="center">
  <a href="https://oxidize.lipinskijakub.pl/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/jakub-lipinski/oxidize-for-laravel/main/art/readme/oxidize-lockup-dark.svg">
      <img src="https://raw.githubusercontent.com/jakub-lipinski/oxidize-for-laravel/main/art/readme/oxidize-lockup.svg" alt="Oxidize for Laravel" width="360">
    </picture>
  </a>
</p>

<p align="center"><strong>Run Laravel on PHP and Rust side by side.</strong></p>

<p align="center">
  <a href="https://oxidize.lipinskijakub.pl/">Website</a> ·
  <a href="https://oxidize.lipinskijakub.pl/docs">Documentation</a> ·
  <a href="https://oxidize.lipinskijakub.pl/docs/shop-demo">Try the shop</a> ·
  <a href="https://github.com/jakub-lipinski/oxidize-for-laravel/blob/main/docs/routing.md">Routing guide</a> ·
  <a href="https://github.com/jakub-lipinski/oxidize-for-laravel/issues">Report an issue</a> ·
  <a href="https://github.com/sponsors/jakub-lipinski">Sponsor</a>
</p>

<p align="center">
  <a href="https://github.com/jakub-lipinski/oxidize-for-laravel/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/jakub-lipinski/oxidize-for-laravel/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/jakub-lipinski/oxidize-for-laravel/releases"><img alt="Latest GitHub release" src="https://img.shields.io/github/v/release/jakub-lipinski/oxidize-for-laravel"></a>
  <a href="https://github.com/jakub-lipinski/oxidize-for-laravel/blob/main/LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-6f6b64"></a>
</p>

## About Oxidize

Oxidize connects an existing Laravel PHP application to a Laravel Rust app on the same domain. Send a route such as `/search` to Rust while PHP continues to serve the rest of the site. Customers keep their login and cart as they move between the two apps. If you know Laravel, you can use it without setting up Rust infrastructure by hand.

- **Set up in three commands.** `oxidize:install` creates the Rust app with the official installer and connects it to your PHP app. `oxidize:dev` runs both behind one URL.
- **No settings to copy.** The PHP app's resolved config goes into a manifest the Rust app reads. Secrets stay in the environment variables you already use.
- **Read PHP sessions.** Use database, Redis, file, or cookie sessions, in PHP serialization or JSON. Rust reads them by default and changes them only when you opt in.
- **Reuse authentication and CSRF.** Resolve the same user in Rust, accept the Sanctum API tokens PHP issued, verify form tokens issued by PHP, and honor a password confirmed there.
- **Share the cache, locks and rate limits.** Read and write the PHP cache with PHP's keys, take the same `Cache::lock()` locks, and count requests to both apps against the same `throttle` limits.
- **Compare before you switch.** The `oxidize.shadow` middleware copies a PHP route's traffic to Rust and reports which answers differ, so you see a route match before the proxy sends it to Rust.
- **Send jobs both ways.** Move messages between PHP and Rust over a database or Redis. Queue your existing PHP jobs and broadcast events from Rust with builders `oxidize:jobs` generates, and see them in Horizon.
- **Continue AI chats in Rust.** Stream answers from Rust while PHP's `laravel/ai` and Rust's AI SDK share one conversation history. `oxidize:lang` brings your translations along.
- **Deploy without hand-written configs.** `oxidize:deploy` builds the Rust app and writes its Supervisor and systemd configs, `oxidize:proxy` turns its routes into Nginx, Caddy or Traefik rules, and `oxidize:doctor` checks the whole setup and prints a fix for each problem.

## Sponsors

Oxidize is free, and I build it in my spare time. If it's useful to you, you can [sponsor my work](https://github.com/sponsors/jakub-lipinski). From $25 a month, your logo goes here and on the website.

## Quick start

You need Rust 1.99 or later and the [Laravel Rust CLI](https://laravel.com/rust/docs/installation). In your Laravel 11, 12 or 13 app:

```sh
composer require jakub-lipinski/oxidize-for-laravel
php artisan oxidize:install
php artisan oxidize:dev
```

Open the URL `oxidize:dev` prints. `/oxidize/health` answers from Rust, and after you log in through PHP, `/oxidize/whoami` shows the same user. Every other path is served by your PHP app.

The docs come in three levels:

- [Level 1: Your first Rust endpoint](docs/level-1-first-endpoint.md): install, run, and add a route.
- [Level 2: Integration](docs/level-2-integration.md): the manifest, sessions, authentication, CSRF, Sanctum tokens, the cache, rate limits, models, queues, AI conversations and translations.
- [Level 3: Production](docs/level-3-production.md): proxy generation, front-door trade-offs, `oxidize:deploy` with Supervisor or systemd, monitoring and security. There is also a guide to [Laravel Cloud](docs/laravel-cloud.md). Production still runs two processes, PHP and the Rust binary, behind one proxy.

For coding assistants, see [Coding assistants](docs/coding-assistants.md).

The crate is [`oxidize-laravel`](https://crates.io/crates/oxidize-laravel) on crates.io (`cargo add oxidize-laravel`), which `oxidize:install` adds for you.

## Use Oxidize with your coding assistant

Oxidize ships a guideline and nine skills for Claude Code, Codex, Cursor and other coding assistants. They cover moving a route to Rust, PHP sessions, logins and Sanctum tokens, the PHP cache and rate limits, the queue bridge, AI chats, the shared database, running and deploying both apps, and troubleshooting. With [Laravel Boost](https://laravel.com/docs/boost), select Oxidize when the installer asks about third-party packages:

```sh
php artisan boost:install
```

`oxidize:install` adds the same skills to the Rust app, next to the ones Laravel Rust ships. [Skills, updates and setup without Boost](docs/coding-assistants.md)

## Demo shop

Docker Compose runs the PHP and Rust apps with MySQL, Redis, Mailpit, and Caddy.

```sh
git clone --branch v0.8.0 --depth 1 https://github.com/jakub-lipinski/oxidize-for-laravel.git
cd oxidize-for-laravel/examples
docker compose up
```

Open [the shop on localhost:8080](http://localhost:8080). Sign in as `buyer@example.com` with `oxidize-demo`, add a product to your cart, and search for **Bolt**. Rust reads the cart from PHP and applies the customer's trade discount. Open **Assistant** and let PHP and Rust take turns in one chat. Pick **Ask for a quote** to send a job back to PHP, then open [Mailpit on localhost:8025](http://localhost:8025) to see the email.

If port 8080 is busy, start with `SHOP_PORT=18082 docker compose up`. See the [demo guide](https://github.com/jakub-lipinski/oxidize-for-laravel/tree/main/examples) for routes and configuration.

## Benchmarks

<img src="https://raw.githubusercontent.com/jakub-lipinski/oxidize-for-laravel/main/art/readme/search-benchmark.svg" width="760" alt="Throughput, higher is better (PHP 1,046.7 requests/s, Rust 6,626.1). p95 latency, lower is better (PHP 10.78 ms, Rust 1.80 ms).">

Both endpoints returned the same 24 results from a 50,000-product MySQL catalog. The measurements include Caddy, middleware, the database query, and JSON encoding in the demo stack. [Full results, hardware, and reproduction steps](https://github.com/jakub-lipinski/oxidize-for-laravel/tree/main/examples#search-benchmark)

Streaming AI chats gain more. With 500 chats open at once, 2 CPUs and 512 MB for each app, the median wait for the first word was 13.7 seconds with PHP-FPM and 100 workers, and 0.6 seconds with Rust. [Results and method](https://github.com/jakub-lipinski/oxidize-for-laravel/tree/main/examples#open-chats)

## Tests

```sh
cargo nextest run --workspace
composer install
composer test
```

The workspace passed **153 Rust tests**. The PHP package passed **117 tests per combination** across PHP 8.3 and 8.4 with Laravel 11, 12, and 13. Service-backed tests cover shared sessions, both queue directions with Horizon, existing PHP jobs and broadcasts queued from Rust, and a cache entry, lock, rate limit and Sanctum token shared by both apps, and CI checks the generated demo models against MySQL. Six gate scripts in `scripts/gates/` test the installer, the manifest, `oxidize:dev`, the generated proxy configs, the doctor and `oxidize:deploy` under Supervisor and systemd on a fresh Laravel 13 app, on Linux, macOS and Windows. Keep Redis running when running the PHP tests locally. [Wire-format coverage](https://github.com/jakub-lipinski/oxidize-for-laravel/blob/main/SECURITY.md#wire-format-test-coverage) · [CI workflow](https://github.com/jakub-lipinski/oxidize-for-laravel/actions/workflows/ci.yml)

## Compatibility and docs

| | Supported in 0.8.0 |
| --- | --- |
| PHP application | Laravel 11–13, with each version's PHP requirements |
| Rust application | Rust 1.99+, Laravel Rust 0.7.x, and the Laravel Rust CLI |
| Database models | SQLite, MySQL/MariaDB, and PostgreSQL |
| License | MIT |

PHP owns the shared schema. Run Rust migrations on a separate database or schema. Session writes are opt-in. A session store outage gives a guest session by default and can be configured to return HTTP 503.

[Routing recipes](https://github.com/jakub-lipinski/oxidize-for-laravel/blob/main/docs/routing.md) · [Security and vulnerability reporting](https://github.com/jakub-lipinski/oxidize-for-laravel/blob/main/SECURITY.md) · [Releases](https://github.com/jakub-lipinski/oxidize-for-laravel/releases)

Oxidize is an independent open-source project released under the [MIT license](https://github.com/jakub-lipinski/oxidize-for-laravel/blob/main/LICENSE).
