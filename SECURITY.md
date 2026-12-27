# Security

Report suspected vulnerabilities privately through [GitHub Security Advisories](https://github.com/jakub-lipinski/oxidize-for-laravel/security/advisories/new). Include affected versions and the relevant configuration with keys, credentials, cookies and session data removed.

## Release review

- **PHP serialization.** The Rust parser returns inert values. PHP class names, properties, enum cases and references are data. It does not instantiate PHP objects, call hooks or resolve references. It rejects custom-serialized objects (`C:`), invalid lengths and trailing input. Defaults are 8 MiB of serialized input and 128 levels of nested arrays and objects. Those are parser limits. Configure HTTP header and backend limits separately.
- **Authentication and integrity.** CBC payload MACs, cookie name prefixes, CSRF tokens, remember tokens and password fingerprints use constant-time comparisons. GCM verifies its authentication tag through RustCrypto. The PHP diagnostic handshake uses `hash_equals` with a signed, short-lived challenge and requires a direct loopback request.
- **Error handling.** Request-level session errors and outage warnings omit backend errors and session values. Cookie and session debug output is redacted. Keep application debug mode off on public deployments and avoid logging request cookies, query bindings or job arguments in your application's telemetry.
- **Writes.** Rust leaves PHP sessions read-only unless `OXIDIZE_SESSION_WRITES=true`. Writes update an existing session and can race with PHP's end-of-request save. PHP owns the shared schema. Keep Rust migrations on a separate database or schema.
- **Cookie flags.** PHP controls the session ID cookie. When Rust writes a cookie-driver data cookie, it mirrors the configured PHP path, domain, Secure, HttpOnly, SameSite, Partitioned and expiry settings. Enable Secure under HTTPS and align the session cookie configuration in both apps.
- **Key rotation.** Set the same current key and previous keys in PHP and Oxidize. Reading cookies can use previous keys, and new encryption uses the current key. Keep previous keys only for the rotation window. PHP password fingerprints and remember cookies can require users to sign in again after rotating the current key.
- **Tampering and outages.** Invalid session cookies produce a guest session and do not fall back to remember-me authentication. An invalid remember cookie cannot authenticate a user. A session store read failure emits a warning and defaults to a guest session, with session writes disabled for that request. Set `OXIDIZE_SESSION_FAIL_CLOSED=true` to return HTTP 503 instead. A missing or expired session still supports normal remember-me authentication. Protected write routes should use the PHP CSRF middleware.

- **Diagnostics (0.2).** `GET /_oxidize/probe` answers unsigned requests with the runtime and version only. Session details need an `X-Oxidize-Probe` HMAC-SHA256 signature keyed with the PHP `APP_KEY`, at most 60 seconds old and compared in constant time, and cover only the caller's own session: the cookie name, whether it was found and readable, the doctor's probe value and the user ID. A wrong signature gets a 403. `oxidize:doctor` destroys the probe session it writes.
- **Manifest (0.2).** `rust/oxidize.json` holds no secrets: Redis URLs lose their password, and keys and database passwords stay in the environment. A manifest that exists but can't be read stops the Rust app at boot instead of falling back to other settings.
- **Front door (0.2).** Front-door mode forwards requests to PHP unchanged, cookies included, and is meant for development. It runs only when `OXIDIZE_FRONT_DOOR` is set. Since 0.5 it registers a catch-all route for every method, still outside middleware groups, so it adds no body limit or timeout of its own and PHP applies its own CSRF check to forwarded forms.
- **Sanctum tokens (0.3).** `PhpSanctum` looks a token up the way `PersonalAccessToken::findToken()` does and compares the SHA-256 of its secret with the stored hash in constant time. It rejects tokens of another owner type, past `sanctum.expiration` or their `expires_at`. Tokens and their hashes are never logged. `last_used_at` is written only with `OXIDIZE_SANCTUM_LAST_USED=true`.
- **Cache (0.3).** Values read from the PHP cache go through the same inert `unserialize` as sessions. Entries holding PHP objects are returned as data, never instantiated. Rust writes to the PHP cache only when application code calls a writing method or a route uses `PhpThrottle`.
- **Cache locks (0.4).** A lock's owner is 16 random alphanumeric characters from the operating system's generator, as `Str::random()` makes them. Releasing checks the owner on Redis with PHP's own Lua script and on the database with the owner in the `WHERE`. `force_release` ignores the owner, as in PHP.
- **Queued PHP classes (0.4).** The PHP worker unserializes what Rust queues, as it does any job. Rust writes only the class `oxidize:jobs` described in the PHP app, the values PHP serialized for it then, and constructor arguments that are scalars, arrays built from JSON (never objects), enum cases checked against the class's cases, and model identifiers. A description of another format is refused.
- **Shadow requests (0.3).** PHP signs copies with HMAC-SHA256 keyed with `APP_KEY` over the time, path and query. Rust accepts a signature for 60 seconds and only for the request's own path, compared in constant time, and then skips rate-limit counting, session saves and `last_used_at`. An unsigned or invalid header is ignored, so a client can't use it to skip a limit. Mismatch logs list the differing JSON paths, not values, unless `OXIDIZE_SHADOW_LOG_VALUES=true`.
- **AI conversations (0.7).** `PhpConversations::find` returns a conversation only to the user it belongs to, by type and ID, and answers 404 for someone else's, so its existence isn't revealed. The user ID must come from the login, never from the request. Rust adds rows only with `OXIDIZE_AI_WRITES=true`, never changes or deletes stored messages, and refuses to store a turn that waits for a tool approval, so an approval given in one app can't be replayed in the other. Prompts and answers are never logged.
- **Repeated writes (0.7).** Laravel Rust 0.5 runs a query again when its connection drops, even if the server had already done the work. Pushes to the PHP queue and changes to cache counters run in a transaction, which the framework doesn't repeat, so a lost connection returns an error instead of a second job or count.
- **Password confirmation (0.8).** `PhpRequirePassword` reads the time of the confirmation from the PHP session, which only PHP writes, and refuses a session without one. It doesn't identify the user, so it belongs after `PhpAuth`. A remember-me login has no confirmation. Models imported from a users table with Fortify's columns leave the two-factor secret and recovery codes out of their JSON.
- **Deploy (0.5.1).** `oxidize:deploy` sets `APP_ENV` and `APP_DEBUG` in `rust/.env` to the PHP app's values, so the Rust app doesn't keep the template's `APP_DEBUG=true` in production. When it writes `rust/.env` on a new server, the file holds `APP_KEY` and the database URL with its password, like the one `oxidize:install` writes; it is ignored by Git and never printed. The files in `rust/deploy/` hold only paths, names and the user, and are ignored by Git too.

## Wire-format test coverage

LLVM line coverage from the Rust package's automated suite with the SQLite, MySQL and default Redis features enabled. The separate service-backed end-to-end runs are outside this coverage measurement.

| Code | Covered lines |
| --- | ---: |
| PHP serialization and JSON conversion | 351/361 (97.2%) |
| Encryption | 238/247 (96.4%) |
| Cookie validation and prefixes | 23/23 (100%) |
| Authentication and CSRF | 213/233 (91.4%) |
| Session formats and stores | 705/923 (76.4%) |
| PHP job serialization and delivery | 166/213 (77.9%) |
| Rust queue envelopes and driver | 156/322 (48.4%) |

Reproduce with `cargo llvm-cov -p oxidize-laravel --features database-sqlite,database-mysql`.
