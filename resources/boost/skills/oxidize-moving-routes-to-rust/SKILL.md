---
name: oxidize-moving-routes-to-rust
description: Moves a route from the Laravel PHP app to the Laravel Rust app with Oxidize, one path at a time, and checks that both versions answer the same. Use when porting an endpoint or page to Rust, adding a new Rust route on the shared domain, or moving a route back to PHP.
---

# Moving a route to Rust

The Rust app's router is the only list of routes that move. A route defined in Rust is served by Rust, in development (`php artisan oxidize:dev`) and through the proxy rules `php artisan oxidize:proxy` generates. There is nothing to register on the PHP side.

## Before you start

- Read the PHP implementation end to end: route, middleware, controller, Form Request, policies, queries, resources and views. Note what it reads from the session or the logged-in user, which tables it touches and what it queues.
- Pick a route whose work Rust can do on its own: reads from the shared database, the PHP session and user, and queue messages back to PHP. Keep in PHP anything that depends on broadcasting auth, Livewire or Inertia state, or code you'd have to port in bulk.
- Find the Laravel Rust APIs in the Rust app's version-matched docs (its `writing-laravel-rust-apps` skill). Don't port PHP code line by line.

## Steps

1. **Models.** Generate models for the tables the route reads: `php artisan oxidize:import products categories`. Declare the new modules in `src/models/mod.rs`. Don't write migrations: PHP owns the schema (see the `oxidize-shared-database` skill).
2. **Handler and route.** Add the handler under `src/http/handlers/` and register it in `src/routes/web.rs` (or `api.rs`) with the same path and parameters as the PHP route. `/posts/{post}` in PHP is `/posts/{post}` in Rust.
3. **Who is calling.** For logged-in users or session data, use `PhpAuth` and `PhpSession`, and for Sanctum tokens `PhpSanctum` (see `oxidize-php-auth-and-csrf` and `oxidize-php-sessions`). For a POST from a PHP-rendered form, add `PhpCsrf` and skip the Rust `PreventRequestForgery`. A PHP `throttle` middleware becomes `PhpThrottle`, and cached data comes from `PhpCache` (see `oxidize-cache-and-rate-limits`).
4. **Side effects.** Work that PHP does after the response (mail, notifications, jobs) goes back to PHP with `oxidize_laravel::to_php(..)` (see `oxidize-queue-bridge`).
   Text the PHP route translates with `__()` or `trans_choice()` comes along with `php artisan oxidize:lang`, which writes `rust/lang/{locale}.json` for `lang::get!` and `lang::choice!`. Rust's keys are the English texts, not `messages.welcome`. An endpoint that streams an AI answer has its own skill, `oxidize-ai`.
5. **Tests.** Write a Rust feature test for the handler. Keep the PHP test for the old route passing until the PHP route is removed.
6. **Compare.** Run `php artisan oxidize:dev` and request the path. Compare the Rust answer with the PHP one for a guest and a logged-in user: status, JSON keys and values, redirects and cookies. Temporarily remove the Rust route to get the PHP answer on the same URL. For real traffic, add the `oxidize.shadow` middleware to the PHP route while PHP still serves it: PHP answers, a copy of each GET goes to Rust, and `php artisan oxidize:shadow` lists the routes whose answers differ and which JSON paths. Put fields that legitimately differ in `config('oxidize.shadow.ignore')`.
7. **Proxy.** For staging and production, regenerate the proxy rules and review the diff: `php artisan oxidize:proxy nginx --output=deploy/nginx.conf`.
8. **Clean up later.** Remove `oxidize.shadow` from the PHP route once the proxy sends it to Rust. Delete the PHP route and code only after the Rust route has served production traffic without problems. Until then it's the rollback.

## Rules

- Keep the path, HTTP methods, status codes, redirects and response shape identical unless the task says otherwise. Clients and the proxy don't know which app answers.
- The proxy routes by path, not method: once `/orders/{id}` is a Rust route, every method on that path goes to Rust. Port all methods the PHP app serves on that path, or choose a different path.
- A path segment parameter in Rust (`{id}`) matches one segment; `{*path}` matches the rest. Optional parameters are `{year?}`.
- Don't add a `route.fallback(..)` or a catch-all such as `route.any("/{*path}", ..)` to the Rust app. In front-door mode Oxidize registers both to send unmatched requests to PHP, and an app fallback replaces Oxidize's for `/`.
- New Rust apps answer `/` and `/api/version`. `oxidize:install` comments those starter routes out so PHP keeps them. Don't restore them unless Rust should own those paths.

## Moving a route back to PHP

Remove the route from the Rust router, regenerate the proxy config, reload the proxy. The PHP route takes over as soon as Rust stops matching the path.

## Verify

- `cargo test` and `cargo clippy` in `rust/`, the PHP test suite in the PHP app.
- `php artisan oxidize:doctor` passes.
- With `oxidize.shadow` on the PHP route, `php artisan oxidize:shadow` reports no differences or errors for it (it exits with 0).
- In front-door mode, `curl -i` the path and check the response came from Rust (Rust logs are prefixed `[rust]` in `oxidize:dev`).
