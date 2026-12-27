# Level 3: Production

In production you still run two applications: your PHP app (PHP-FPM, FrankenPHP or Octane) and the Laravel Rust binary, each with its own queue worker, behind one reverse proxy. Oxidize generates the proxy rules and checks that the pieces agree, but it doesn't merge the two runtimes into one process.

## Compare a route before you switch

Before the proxy sends a route to Rust, let PHP keep answering it and copy its traffic to Rust. Add the `oxidize.shadow` middleware to the PHP route:

```php
Route::get('/products/{product}', [ProductController::class, 'show'])
    ->middleware('oxidize.shadow');      // or oxidize.shadow:10 to copy 10% of requests
```

After PHP sends its response, the middleware sends the same `GET` request to the Rust app with the client's cookies and `Authorization` header, and compares the answers: the status, a redirect's target, JSON value by value, or else the whole body. The client only ever sees PHP's response. Check the results:

```sh
php artisan oxidize:shadow
```

It lists each route with how many requests were compared, how many matched and differed, how many copies Rust didn't answer, the average time PHP took and the average round trip to Rust, and the paths that differed last. The command exits with 1 while any route has differences or errors, and `--reset` starts over. Set the Rust URL with `OXIDIZE_SHADOW_URL` (default `http://127.0.0.1:8000`). Fields that legitimately differ, such as timestamps, go in `oxidize.shadow.ignore` as dot paths with `*` for any segment, for example `data.*.updated_at`. Mismatches are logged with the paths that differ; set `OXIDIZE_SHADOW_LOG_VALUES=true` to log the values too. Listen for `Oxidize\Events\ShadowCompared` to send results to your metrics.

Copies carry a signed `X-Oxidize-Shadow` header. Rust doesn't count them against `PhpThrottle` limits, doesn't save PHP session changes and doesn't touch a token's `last_used_at`. Handlers with other side effects, such as dispatching a job, can check `oxidize_laravel::shadow::is_shadow(&request)`. Only `GET` and `HEAD` requests are copied. With PHP-FPM or FrankenPHP the copy happens after the client got its response; `php artisan serve` waits for it.

When a route has matched for long enough, generate the proxy rules and remove the middleware.

## Generate the proxy rules

The Rust app's routes decide what goes to Rust. Oxidize reads them with `laravel route:list --json` and writes the matching rules:

```sh
php artisan oxidize:proxy nginx   --php-upstream=unix:/run/php/php8.4-fpm.sock --rust-upstream=http://127.0.0.1:8000
php artisan oxidize:proxy caddy   --php-upstream=fastcgi://127.0.0.1:9000
php artisan oxidize:proxy traefik --php-upstream=http://php:8080 --rust-upstream=http://rust:8000
```

The command prints the configuration. With `--output=<file>` it writes the file, and when the file already exists it shows a diff first (`--dry-run` shows only the diff). It never touches a server file you didn't name.

How Rust routes become proxy rules:

| Rust route | Matches |
| --- | --- |
| `/search` | `/search` and `/search/` |
| `/search/{query}`, `/blog/{post:slug}` | one path segment in place of the parameter |
| `/users/user-{id}` | `user-` followed by one segment |
| `/archive/{year?}/{month?}` | `/archive`, `/archive/2026` and `/archive/2026/10` |
| `/files/{*path}` | `/files/` followed by anything, slashes included |
| a route with a domain | the same paths on matching hosts |

Proxies route by path, so a path belongs to one app whatever the HTTP method. The fallback route, the front door's catch-all route and framework routes such as `/broadcasting/auth` stay with PHP unless you pass `--include-framework`. A new Laravel Rust app answers `/` and `/api/version`; `oxidize:install` leaves those starter routes out so your PHP app keeps them.

The workflow for moving a route is: add the route in Rust, regenerate the config, review the diff, reload the proxy. To catch a forgotten regeneration, run `oxidize:proxy ... --output=deploy/nginx.conf --dry-run` in CI and fail on a diff, or commit the generated file and compare it.

The generated rules close idle connections to Rust after 60 seconds. Laravel Rust closes them after 75 (`SERVER_IDLE_TIMEOUT`), and a proxy that keeps them longer, as Caddy and Traefik do by default, can send a request on a connection Rust is closing and answer 502. If you lower `SERVER_IDLE_TIMEOUT`, keep it above 60.

PHP upstreams: `http://host:port` proxies to an HTTP server such as FrankenPHP, Octane or another Nginx. `fastcgi://host:port` and `unix:/path/to/php-fpm.sock` talk to PHP-FPM directly and need `--root`, the PHP app's `public` directory. Traefik only proxies HTTP.

### Laravel Cloud

Laravel Cloud runs each application on its own domain, so the two apps are two Cloud applications behind a Cloudflare Worker that splits the paths. [Laravel Cloud](laravel-cloud.md) has the settings and the Worker.

## Front-door mode is for development

`oxidize:dev` puts the Rust app in front: it serves its own routes and passes every other request to PHP. That keeps development to one command, but in production it would make the Rust process a single point of failure for the whole site, and add a hop to every PHP request. In production, put Nginx, Caddy or Traefik in front of both apps. The front door only runs when `OXIDIZE_FRONT_DOOR` is set.

Two things differ from a proxy in development. A `POST`, `PUT` or `DELETE` to `/` itself gets a 404 from Rust, because Laravel Rust fallbacks answer only `GET` and `HEAD` and the front door's catch-all route can't match `/`. Forms posted to any other path reach PHP, uploaded files included. And files in the Rust app's `public/` directory are served by PHP, which usually means a 404; Vite serves the Rust app's assets during development.

A Herd site on HTTPS works behind the front door without `trustProxies`: in the `local` environment, the PHP package takes the scheme from the front door for requests from the same machine.

## Run the processes

On the server, after `composer install`, run:

```sh
php artisan oxidize:deploy
```

It builds the release binary with `cargo build --release` and writes three files to `rust/deploy/` with this server's paths: `supervisor.conf`, which runs the Rust server and its worker (`queue:work oxidize`), and the same two processes as systemd units. It also sets `APP_ENV` and `APP_DEBUG` in `rust/.env` to the PHP app's values, because a new Laravel Rust app starts with `APP_DEBUG=true`, which shows error details to anyone. `rust/.env` isn't in Git, so on a new server the command writes it the way `oxidize:install` does, from the PHP app's key, database and Redis settings.

The processes are named after `APP_NAME`, such as `shop-rust` and `shop-rust-worker`. `--name` and `--user` change the name and the user they run as, and `--skip-build` uses a binary you already built. The first time, add the files to Supervisor or systemd, with the commands it prints:

```sh
sudo ln -sf /srv/shop/rust/deploy/supervisor.conf /etc/supervisor/conf.d/shop-rust.conf && sudo supervisorctl update
```

After every later deploy, restart both processes so they run the new binary:

```sh
sudo supervisorctl restart shop-rust shop-rust-worker
```

The Rust server listens on `127.0.0.1:8000`; set `SERVER_PORT` in `rust/.env` to change it. If your Rust routes render pages with Vite assets, also run `npm ci && npm run build` in `rust/`. To load them from a CDN, set `ASSET_URL` in `rust/.env`. Laravel Rust reads it when the app starts, so the same build works with and without a CDN. The CDN has to allow cross-origin requests from your domain.

Keep your PHP workers as they are. They run the jobs Rust sends with `to_php()`. With Docker, run the Rust binary in its own container next to PHP. `examples/docker-compose.yml` runs PHP-FPM, Nginx, the Rust app, MySQL, Redis, Mailpit and Caddy together.

## Deploy

1. Deploy the PHP app as usual. `composer install` runs the manifest hook, so `rust/oxidize.json` matches the release's PHP config. If you build the Rust app in a separate step, run `php artisan oxidize:manifest --path=<release>/rust/oxidize.json` there.
2. Run `php artisan oxidize:deploy` and restart the Rust server and worker.
3. Regenerate the proxy config if Rust routes changed, and reload the proxy.
4. Restart the Rust server and worker whenever the manifest changes. The Rust app reads it at boot, and a broken manifest stops it from starting rather than serving with wrong settings.

A deploy script then ends with:

```sh
php artisan migrate --force
php artisan oxidize:deploy
sudo supervisorctl restart shop-rust shop-rust-worker
```

Release the Composer package and the crate in lockstep: `jakub-lipinski/oxidize-for-laravel` and `oxidize-laravel` share version numbers, and the doctor flags a mismatch.

## Check everything with the doctor

```sh
php artisan oxidize:doctor --rust-url=http://127.0.0.1:8000 --url=https://shop.example.com
```

It reports each area with a fix for every failure:

```text
  PHP app ................................................ PASS
  Laravel 13.45.0, database sessions.
  Rust toolchain ......................................... PASS
  rustc 1.100.1, the Laravel CLI, and the provider in src/app.rs.
  Manifest ............................................... FAIL
  rust/oxidize.json is stale: the PHP config changed since it was written (sha256:…, now sha256:…).
  Fix: Run: php artisan oxidize:manifest (or php artisan oxidize:doctor --fix), then restart the Rust app.
  Database ............................................... PASS
  Both apps use the same sqlite database.
  ...

   ERROR  8/9 passed.
```

The areas are the PHP app, the Rust toolchain and provider, manifest freshness, the shared database, a real session round trip (PHP writes a session, Rust reads it back), the auth bridge, the cache store and prefix, the queue bridge, the AI conversation tables when PHP has `laravel/ai`, the API token table when it has Sanctum, the proxy (a request to `/_oxidize/probe` through the public URL must reach Rust), and the PHP and Rust versions. `--fix` applies only local fixes: it regenerates the manifest, registers a missing provider in `rust/src/app.rs`, and writes proxy configs to `rust/proxy/`. It lists what it changed and never touches a server.

The Rust app has a doctor too, `laravel oxidize:doctor`, which compares its configuration with the PHP app's through a signed local handshake. See the [routing guide](routing.md) for the demo shop's proxy setup.

## Monitoring

- `/oxidize/health`, added by the installer, answers from the Rust app. `/_oxidize/probe` without a signature answers `{"runtime":"rust"}`. Use either as the proxy's or orchestrator's health check.
- Watch the Rust log for the boot warnings Oxidize writes: a missing manifest, deprecated `OXIDIZE_*` variables, and session store read failures.
- Run the doctor against staging after each deploy.

## Security

- `/_oxidize/probe` returns session details only for requests signed with the PHP `APP_KEY`, valid for 60 seconds, and only about the caller's own session. A wrong signature gets a 403.
- Shadow requests are signed like the probe, with the path and query in the signature. A wrong or older signature makes a copy an ordinary request.
- Sanctum tokens are compared like PHP does: the stored SHA-256 with `hash_equals` semantics, in constant time. Tokens are never logged.
- The handshake behind `laravel oxidize:doctor` answers only loopback requests in the `local` and `testing` environments, signed with `OXIDIZE_HANDSHAKE_SECRET`.
- Session reads are read-only by default, MACs are compared in constant time, and neither secrets nor session payloads are logged. A tampered cookie is a guest. A session store outage is a guest too, or a 503 with `OXIDIZE_SESSION_FAIL_CLOSED=true`.

[SECURITY.md](../SECURITY.md) has the full review and how to report a vulnerability.
