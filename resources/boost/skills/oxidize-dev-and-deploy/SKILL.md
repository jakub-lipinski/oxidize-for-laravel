---
name: oxidize-dev-and-deploy
description: Runs the Laravel PHP app and the Laravel Rust app together in development with php artisan oxidize:dev, and deploys both behind one domain with php artisan oxidize:deploy (release build, Supervisor and systemd configs) and proxy rules from php artisan oxidize:proxy. Use when starting or debugging the local setup, writing Nginx, Caddy or Traefik config, Supervisor or systemd units, Docker, CI checks, or a deploy script for an app that uses Oxidize.
---

# Running and deploying both apps

There are always two applications: the PHP app (PHP-FPM, FrankenPHP or Octane) and the Laravel Rust binary, each with its own queue worker. Oxidize connects them; it doesn't merge them into one process.

## Development

```sh
php artisan oxidize:dev                 # one URL, from port 8000
php artisan oxidize:dev --port=9000 --php-port=9100
php artisan oxidize:dev --no-herd       # use php artisan serve even when Herd serves the app
```

It regenerates the manifest, starts `php artisan serve` (or uses the Herd site) and `laravel dev` in `rust/`, and prints one URL. Rust serves its own routes there and passes every other request to PHP (front-door mode, `OXIDIZE_FRONT_DOOR`), with methods, headers, cookies, bodies, redirects and WebSocket upgrades intact. `laravel dev` rebuilds Rust on save and runs `queue:work oxidize`. Logs are prefixed `[php]` and `[rust]`. Ctrl+C stops everything.

- Always open the one URL, not PHP's own port, which only serves PHP: Rust routes get PHP's 404 there.
- Herd sites on HTTPS and file uploads work through that URL since Oxidize 0.7.1. Don't add `trustProxies` for `oxidize:dev`.
- `laravel` must be the Laravel Rust CLI. Herd and the Composer installer also ship a `laravel` command: `laravel --version` must print `Laravel CLI`.
- Don't start the Rust app from your own PHP process: Laravel's PHP `.env` leaks into child processes and the Rust app refuses some of its values. `oxidize:dev` cleans that environment for you.

## Production

Front-door mode is for development. In production, put Nginx, Caddy or Traefik in front of both apps and route by path.

Generate the rules from the Rust routes:

```sh
php artisan oxidize:proxy nginx   --php-upstream=unix:/run/php/php8.4-fpm.sock --rust-upstream=http://127.0.0.1:8000 --output=deploy/nginx.conf
php artisan oxidize:proxy caddy   --php-upstream=fastcgi://127.0.0.1:9000 --output=deploy/Caddyfile
php artisan oxidize:proxy traefik --php-upstream=http://php:8080 --rust-upstream=http://rust:8000 --output=deploy/traefik.yml
```

- Without `--output` it prints the config. With `--output` it shows a diff before overwriting; `--dry-run` only shows the diff. Commit the generated file and review its diff whenever Rust routes change.
- `fastcgi://` and `unix:` upstreams talk to PHP-FPM and need `--root` (the PHP `public` directory) when it differs from this app's. Traefik only proxies HTTP.
- Framework routes such as `/broadcasting/auth` stay with PHP unless you pass `--include-framework`.
- In CI, run the same command with `--dry-run` and fail on a diff to catch a forgotten regeneration.

## Deploy order

1. Deploy the PHP app as usual. `composer install` runs the manifest hook (`oxidize:manifest --if-installed`), so `rust/oxidize.json` matches the release's PHP config. If Rust is built elsewhere, run `php artisan oxidize:manifest --path=<release>/rust/oxidize.json` there. The manifest is environment-specific and ignored by Git: generate it in every environment, never commit it.
2. Run PHP migrations. They must be compatible with the Rust binary that's still running.
3. `php artisan oxidize:deploy`: builds the release binary, writes `rust/.env` on a server that has none (from the PHP app's key, database and Redis settings), sets `APP_ENV` and `APP_DEBUG` there to the PHP app's values, and writes `rust/deploy/supervisor.conf` plus `<name>.service` and `<name>-worker.service` for systemd. `--name` (default `APP_NAME` plus `-rust`), `--user`, `--skip-build`. It prints the one-time commands that link the files into Supervisor or systemd.
4. Restart the Rust server and its worker (`queue:work oxidize`), such as `sudo supervisorctl restart shop-rust shop-rust-worker`. Restart them whenever the manifest changes, because Rust reads it at boot. A broken manifest stops Rust from starting instead of serving with wrong settings.
5. Regenerate and reload the proxy config if Rust routes changed. If the PHP app's translations changed and Rust uses them, commit the output of `php artisan oxidize:lang` before the build (`--check` in CI).
6. Run `php artisan oxidize:doctor --rust-url=<rust> --url=<public url>` against the environment.

Keep the Composer package and the crate on the same minor version (`composer.json` and `rust/Cargo.toml`); the doctor fails on a mismatch.

## Processes

- Rust server: `rust/target/release/<binary>` with `SERVER_HOST` and `SERVER_PORT`, under Supervisor or systemd (both written by `oxidize:deploy`) or its own container.
- Rust worker: the same binary with `queue:work oxidize`.
- PHP workers stay as they are; they run the messages Rust sends with `to_php(..)`.
- Health checks: `/oxidize/health` (added by `oxidize:install`) or the unsigned `/_oxidize/probe`.

## Laravel Cloud

Each Cloud application has one runtime and its own domain: create two from the same repository (root directories `/` and `rust`), with the same database and cache attached, and split the paths with a Cloudflare Worker. The settings and the Worker are in the PHP app's `vendor/jakub-lipinski/oxidize-for-laravel/docs/laravel-cloud.md`. What breaks without them:

- `rust/oxidize.json` is ignored by Git, so the build lacks it and everyone is a guest. Commit a manifest made in the Cloud environment as `rust/oxidize.production.json` and set `OXIDIZE_MANIFEST=oxidize.production.json`.
- Cloud gives the apps different `APP_KEY`s. Set the PHP app's key in both, and the public domain as `APP_URL`.
- Turn off `migrate --force` in the Rust application, and set `SESSION_DRIVER=cookie`, `CACHE_STORE=memory` and `QUEUE_CONNECTION=sync` there.
- Managed queues don't run what Rust sends with `to_php()`. Add a `queue:work database` or `queue:work redis` worker.
