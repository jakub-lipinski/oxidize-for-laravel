---
name: oxidize-php-sessions
description: Reads, and with an explicit opt-in writes, the Laravel PHP app's session from Laravel Rust handlers with Oxidize's PhpSession extractor. Use when a Rust route needs data PHP keeps in the session (cart, locale, flash messages, url.intended), or when session values look missing, stale or empty in Rust.
---

# PHP sessions in Rust

The PHP app owns its sessions. Rust reads them with `PhpSession`, in every driver PHP uses (`database`, `redis`, `file`, `cookie`), in both `php` and `json` serialization, and with `SESSION_ENCRYPT`. The Rust app keeps a session of its own under a different cookie (`oxidize:install` sets `SESSION_COOKIE=<php cookie>-rust` and `SESSION_DRIVER=cookie` in `rust/.env`). Don't confuse the two.

## Reading

```rust
use oxidize_laravel::PhpSession;

pub async fn cart(session: PhpSession) -> laravel::Result<Json<Value>> {
    let items: Option<Vec<CartItem>> = session.get("cart.items")?;
    let locale: Option<String> = session.get("locale")?;

    Ok(Json(json!({ "items": items.unwrap_or_default(), "locale": locale })))
}
```

- `get::<T>(key)` takes dot notation like PHP's `session('cart.items')` and deserializes into any `serde` type. It returns `Ok(None)` for a missing key and an error when the value doesn't fit `T`.
- `has(key)`, `value(key)` (the raw `PhpValue`), `all()`, `csrf_token()`, `user_id()` and `user_id_for(guard)` cover the rest. `exists()` says whether the store had a session at all.
- The session is loaded once per request and cached.
- A guest, an expired session, or a cookie that doesn't decrypt is an empty session, never an error. For the logged-in user, use `PhpAuth` (the `oxidize-php-auth-and-csrf` skill), not `user_id()`, which skips the remember-me and password checks.
- PHP objects in a `php`-serialized session (a flashed `ViewErrorBag`, models, value objects) have no JSON form, so `get` fails on them. Read those with `value(key)`, or better, store plain arrays and scalars in PHP when Rust needs them.

## Writing (opt-in)

Writes are off. With `OXIDIZE_SESSION_WRITES=true` in the Rust app, `put(key, value)`, `put_value`, `forget(key)` and `flash(key, value)` change the session, and Oxidize saves it after the response in the session's own format. It only updates sessions that exist (it never creates one), and replays only the keys Rust changed onto a fresh read of the stored session.

PHP saves the whole session at the end of every request. When a PHP and a Rust request for the same session overlap, the one that finishes last wins and the other's change is lost. Use writes only where losing that race is harmless, like a flash message or `url.intended`. Never use them for money, stock, cart contents the user can't redo, or anything security-relevant. Prefer the database or a queue message to PHP for real state.

## Configuration

Oxidize reads the session settings from `rust/oxidize.json` (`php artisan oxidize:manifest`): driver, cookie name, table, connection, lifetime, encryption, Redis prefixes. When a session isn't found, check in this order:

1. `php artisan oxidize:manifest --check`. A stale manifest means a PHP session setting changed. Regenerate it and restart the Rust app.
2. Both apps have the same `APP_KEY` (and `APP_PREVIOUS_KEYS`). Otherwise the PHP cookie doesn't decrypt and every visitor is a guest.
3. The browser sends the PHP cookie to the Rust route: same host, and a cookie `path`/`domain` that covers the Rust path.
4. In containers, the Rust process may reach Redis or the session files at another address: `OXIDIZE_REDIS_HOST`, `OXIDIZE_REDIS_PORT`, `OXIDIZE_REDIS_URL`, `OXIDIZE_REDIS_DB` and `OXIDIZE_SESSION_FILES` override the manifest for that.
5. `php artisan oxidize:doctor` runs a real round trip: PHP writes a session and Rust reads it back.

When the session store is unreachable, Rust logs a warning and treats the visitor as a guest. `OXIDIZE_SESSION_FAIL_CLOSED=true` returns 503 instead.

## Never

- Log session payloads or cookie values.
- Read the `sessions` table or Redis keys yourself. The payload format depends on the PHP settings, and `PhpSession` already handles them.
- Set the Rust app's own `SESSION_DRIVER` to `database` on the shared database. Its sessions table rows are JSON and would break PHP.
