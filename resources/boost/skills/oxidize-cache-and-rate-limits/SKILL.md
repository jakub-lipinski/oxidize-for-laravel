---
name: oxidize-cache-and-rate-limits
description: Reads and writes the Laravel PHP app's cache from a Laravel Rust app, and applies PHP rate limits on Rust routes so both apps count against the same limit, with Oxidize's PhpCache and PhpThrottle. Use when a Rust route reads or fills a cache entry PHP also uses, replaces a PHP route with throttle middleware, or needs a limit shared with PHP.
---

# The PHP cache and rate limits in Rust

The PHP app's cache is shared state like its sessions. `PhpCache` reads and writes it with PHP's keys and format, and `PhpThrottle` counts requests in it exactly as PHP's `throttle` middleware does.

## Reading and writing the cache

`OxidizeServiceProvider` registers `PhpCache`. Take it as `Inject<PhpCache>`:

```rust
use std::time::Duration;
use oxidize_laravel::PhpCache;

pub async fn index(cache: Inject<PhpCache>) -> laravel::Result<Json<Value>> {
    // The entry PHP reads with Cache::get('featured')...
    let featured: Option<Vec<i64>> = cache.get("featured").await?;

    let names: Vec<String> = cache
        .remember("category-names", Duration::from_secs(3600), async || {
            Ok(Category::query().get().await?.into_iter().map(|category| category.name).collect())
        })
        .await?;
    // ...
}
```

- `get`, `get_value`, `has`, `put`, `add`, `increment`, `forget` and `remember` mirror PHP's `Cache` facade on `config('cache.default')`. `cache.store("redis")?` picks another store.
- Keys are PHP's keys. Oxidize adds the cache prefix and the Redis prefix from the manifest.
- Only the `database` and `redis` stores are supported. `file`, `memcached`, `dynamodb` and `array` stores can't be shared.
- Values pass through JSON into any `Serialize + Deserialize` type. Laravel Rust models don't derive `Deserialize`: cache plain values or your own structs. An entry holding a PHP object (an Eloquent model, a collection, a Carbon date) has no Rust type: change the PHP side to cache `->toArray()` or plain values, or read the raw `PhpValue` with `get_value`.
- Rust writes only when your code calls a writing method. Pick TTLs as PHP does for the same key.

## Locks shared with PHP

`cache.lock(name, duration)?` is PHP's `Cache::lock()`: a lock one app holds blocks the other.

```rust
let lock = cache.lock("wallet:42", Duration::from_secs(10))?;
if lock.acquire().await? {
    // PHP's Cache::lock('wallet:42')->get() returns false meanwhile...
    lock.release().await?;
}
```

- `release` frees the lock only for its owner and says whether it did. `force_release` frees it for anyone.
- Hand `lock.owner()` to the other app and release it there with `cache.restore_lock(name, owner)?` or PHP's `Cache::restoreLock($name, $owner)`.
- Dropping a lock doesn't release it. Pick a duration longer than the work, as in PHP.
- Locks use the store's `lock_connection` and `lock_table` from the manifest. A new app's redis store keeps its locks on the `default` connection, not on `cache`.

## Shared rate limits

Replace a PHP `throttle` middleware with `PhpThrottle` on the Rust route, with the same numbers:

```rust
use oxidize_laravel::{PhpLimit, PhpThrottle};

// throttle:60,1
route.get("/search", search::index).middleware(PhpThrottle::new(60, 1));
// throttle:60,1,search (a prefix)
route.get("/search/api", search::api).middleware(PhpThrottle::new(60, 1).prefix("search"));
// throttle:api, with RateLimiter::for('api', fn ($r) => Limit::perMinute(60)->by($r->user()?->id ?: $r->ip()))
route.get("/products", products::index)
    .middleware(PhpThrottle::named("api", PhpLimit::per_minute(60).by_user_or_ip()));
```

- Read the PHP `RateLimiter::for()` definition and repeat its limits and `by()` key. `by_ip()`, `by_user_or_ip()` and `by("fixed")` cover the usual keys; a key computed from other request data has no equivalent.
- Counters live in `config('cache.limiter')`, or the default store. Both apps must see the same client IP: trust the same proxies. Each IPv6 address counts on its own, as in PHP; Laravel Rust's `Throttle` counts its whole `/64` network.
- Don't use Laravel Rust's own `Throttle` for a limit PHP also enforces. It counts with a different algorithm in the Rust cache. PHP's `throttleWithRedis()` isn't supported either.
- A 429 carries `Retry-After`, `X-RateLimit-*` and PHP's message, `Too Many Attempts.`.

## Verify

- `php artisan oxidize:doctor` passes its Cache check (same store and prefix in both apps).
- Hit the Rust route a few times, then check in PHP: `php artisan tinker --execute 'echo app(Illuminate\Cache\RateLimiter::class)->attempts(sha1("|127.0.0.1"));'` for a guest on `throttle:x,y`.
- After a Rust `put`, `php artisan tinker --execute 'dump(cache("key"));'` shows the value.
- While Rust holds a lock, `php artisan tinker --execute 'var_dump(Cache::lock("name", 10)->get());'` prints `bool(false)`.
