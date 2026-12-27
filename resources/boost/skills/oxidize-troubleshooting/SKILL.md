---
name: oxidize-troubleshooting
description: Diagnoses problems between the Laravel PHP app and the Laravel Rust app with php artisan oxidize:doctor, the signed /_oxidize/probe endpoint and the Rust app's boot log. Use when Rust sees a logged-in user as a guest, cookies or sessions don't carry over, CSRF fails with 419 or 403, the Rust app refuses to boot, queue messages don't arrive, a path reaches the wrong app, or the two package versions disagree.
---

# Troubleshooting Oxidize

Start with the doctor, not with guesses. It checks both apps and prints the exact fix for every failure.

```sh
php artisan oxidize:doctor                 # everything; needs both apps running (php artisan oxidize:dev)
php artisan oxidize:doctor --local         # only what works without the running apps
php artisan oxidize:doctor --fix           # apply the safe local fixes, then re-check
php artisan oxidize:doctor --rust-url=http://127.0.0.1:8000 --url=https://staging.example.com
```

It reports the PHP app, the Rust toolchain and provider, manifest freshness, the shared database, a real session round trip (PHP writes a session, Rust reads it back), the auth bridge, the cache, the queue bridge, the AI conversation tables when PHP has `laravel/ai`, the API token table when it has Sanctum, the proxy (whether `/_oxidize/probe` on the public URL reaches Rust) and version lockstep. `--fix` only regenerates the manifest, registers a missing provider in `rust/src/app.rs` and writes proxy configs to `rust/proxy/`. It never touches a server. Apply each printed fix, restart the Rust app when the fix says so, and run the doctor again.

The Rust app has its own check, `laravel oxidize:doctor` in `rust/`, which compares its settings with PHP's through a signed local handshake. It needs `OXIDIZE_HANDSHAKE_SECRET` (the same 32+ characters in both apps) and the PHP app in `local` or `testing`.

## Symptoms and causes

| Symptom | Usual cause | Fix |
| --- | --- | --- |
| Every visitor is a guest in Rust | Different `APP_KEY` in the two apps, or a stale manifest after a session setting changed | Same `APP_KEY` (and `APP_PREVIOUS_KEYS`) in both; `php artisan oxidize:manifest`, restart Rust |
| Guest only on some paths | The PHP cookie's `path` or `domain` doesn't cover the Rust path, or the proxy strips `Cookie` | Check `SESSION_PATH`, `SESSION_DOMAIN` and the proxy config |
| Logged in, but user is `null` | Rust `User` model points at another table, or a different PHP guard | `#[model(table = "...")]`; `PhpAuthServiceProvider::<User>::new().guard("...")` |
| Logged out of Rust after a password change | Expected: the `AuthenticateSession` check | Log in again in PHP |
| 403 with `X-CSRF-Error: token-mismatch`, or 419, on a Rust POST | The route still runs the Rust `PreventRequestForgery` (403 since Laravel Rust 0.3), or lacks `PhpCsrf` | `.without_middleware::<PreventRequestForgery>().middleware(PhpCsrf)` |
| Rust refuses to boot after a change | A broken or unreadable manifest, or a session config that can't work | Read the boot error; `php artisan oxidize:manifest`; check `rust/.env` |
| Rust refuses to boot under `php artisan` | PHP's `.env` leaked into the child process | Start Rust with `oxidize:dev` or `laravel dev` in `rust/`, not from a PHP process of your own |
| A path reaches PHP instead of Rust | The Rust route doesn't exist in the running build, or the proxy config is stale | `laravel route:list` in `rust/`; regenerate with `php artisan oxidize:proxy` |
| The home page answers with a Rust 404 in `oxidize:dev` | The Rust app has its own `route.fallback(..)` | Remove it: it replaces the front door's fallback for `/` |
| A POST, PUT or DELETE to `/` gets a Rust 404 in `oxidize:dev` | Laravel Rust 0.3 fallbacks answer only GET and HEAD, and the front door's catch-all route can't match `/` | Send the form to another path, or test it behind a proxy from `oxidize:proxy` |
| An uploaded file is missing in PHP, or a 502 on upload, in `oxidize:dev` | Oxidize before 0.7.1 lost the body of forms with files | Update both packages |
| No styles or scripts in `oxidize:dev`, with asset URLs on `https://127.0.0.1` | Oxidize before 0.7.1 with a Herd site on HTTPS | Update the Composer package |
| `expected u64, found i64` in an imported model | Oxidize before 0.7.1 imported IDs as `i64` on SQLite and PostgreSQL | Update, then `php artisan oxidize:import <table> --force` |
| Occasional 502 from Rust behind Caddy or Traefik, mostly after a quiet minute | The proxy keeps idle connections longer than Rust's 75 s `SERVER_IDLE_TIMEOUT` | Regenerate the config with `php artisan oxidize:proxy` (it closes them after 60 s), or keep a hand-written proxy's upstream idle timeout under 75 s |
| Messages from Rust never run in PHP | No PHP worker on that connection and queue, or no `Oxidize::handle()` for the name | Start `php artisan queue:work`; register the handler |
| Messages from PHP never run in Rust | No `laravel queue:work oxidize`, a driver mismatch, or no `from_php::<Job>(name)` | Start the worker; regenerate the manifest; route the name |
| Rust can't connect to a Redis that needs TLS | Oxidize before 0.7 ignored `scheme` and `tls://` hosts | Update both packages and regenerate the manifest, or set `OXIDIZE_REDIS_URL=rediss://...` |
| `agent_conversations` has no such column, or the Rust migration for it fails | Both AI SDKs use these table names with different columns | Leave the tables to PHP and use `PhpConversations` (see `oxidize-ai`) |
| `personal_access_tokens` has no such column, or the Rust migration for it fails | Laravel Rust's own tokens use the name of Sanctum's table | Remove `auth.tokens()` and the migration with `auth::tokens_table!`; protect routes with `PhpSanctum` |
| 423 Locked in the browser | `PhpRequirePassword` without a page to send the user to | Set `OXIDIZE_CONFIRM_PASSWORD_URL` in the Rust app |
| Password confirmed in PHP, but Rust asks again | The route uses Laravel Rust's `RequirePassword`, which reads the Rust session | Use `PhpRequirePassword` |
| Rust shows English text that PHP translates | `rust/lang` is missing or older than the PHP translations, or Rust doesn't know the visitor's language | `php artisan oxidize:lang`, restart Rust; call `lang::set_locale` in a middleware |
| Doctor: versions differ | Composer package and crate on different minor versions | `composer require jakub-lipinski/oxidize-for-laravel:^X.Y` or `cargo add oxidize-laravel@X.Y.Z` in `rust/` |

## The probe

`GET /_oxidize/probe` is always registered by the Rust provider. Without a signature it answers `{"runtime":"rust","oxidize":"<version>"}`, which tells you whether a request reached Rust. With a valid `X-Oxidize-Probe` header signed with the PHP `APP_KEY` (the doctor builds it; it's valid for 60 seconds) it also reports how Rust reads the caller's PHP session, the registered `PhpAuth` guards and the queue settings. A wrong signature is a 403.

## Logs

- In `oxidize:dev`, lines are prefixed `[php]` and `[rust]`.
- At boot the Rust app warns about a missing manifest and deprecated `OXIDIZE_*` copies of PHP settings. Remove those copies once the manifest is in place.
- Session store read failures are logged as warnings, and the visitor is treated as a guest (or gets a 503 with `OXIDIZE_SESSION_FAIL_CLOSED=true`).
- Oxidize never logs secrets, cookies or session payloads. Don't add logging that does, even temporarily.

## When the doctor passes but something is still wrong

Reproduce it with `curl -i` on the one URL from `oxidize:dev`, with the browser's cookies, and compare the request PHP sees with the one Rust sees. Check the version-matched Oxidize docs in the PHP app's `vendor/jakub-lipinski/oxidize-for-laravel/docs/` and the crate's module docs before changing configuration.
