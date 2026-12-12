---
name: oxidize-queue-bridge
description: Sends background work between the Laravel PHP app and the Laravel Rust app through Oxidize's queue bridge, with to_php() in Rust, Oxidize::handle() and Oxidize::toRust() in PHP, from_php() routing to Rust jobs, and php artisan oxidize:jobs builders that queue existing PHP jobs and broadcast events from Rust. Use when a Rust route must trigger mail, notifications, broadcasts or other PHP jobs, when PHP must hand work to Rust, or when bridged messages fail, retry or never arrive.
---

# Queue messages between PHP and Rust

The two apps never share a `jobs` or `failed_jobs` table: their payloads and table shapes differ, and each worker would fail the other's jobs. Messages travel in a small versioned envelope with a name and a JSON payload, and each side runs them with its own worker.

## Rust to PHP

In Rust:

```rust
use std::time::Duration;

let id = oxidize_laravel::to_php("orders.confirmation", json!({ "order_id": order.id }))
    .on_queue("default")                 // optional
    .delay(Duration::from_secs(30))      // optional
    .tries(3)                            // optional
    .backoff([Duration::from_secs(10)])  // optional
    .dispatch()
    .await?;
```

In PHP, register a handler for the name in a service provider's `boot()`:

```php
use Oxidize\Facades\Oxidize;

Oxidize::handle('orders.confirmation', SendOrderConfirmation::class);
```

```php
use Oxidize\Jobs\HandleRustMessage;

class SendOrderConfirmation
{
    /** @param  array{order_id: int}  $payload */
    public function handle(array $payload, array $message, HandleRustMessage $job): void
    {
        // $message['id'] is unique per message: use it to make the handler idempotent.
    }
}
```

`to_php` writes a genuine Laravel job (`Oxidize\Jobs\HandleRustMessage`) into the PHP app's `database` or `redis` queue (`OXIDIZE_PHP_QUEUE_CONNECTION`, default from the manifest), so `php artisan queue:work` or Horizon runs it with the usual retries and `failed_jobs`. The handler is resolved from the container, so constructor injection works. An unknown name fails at once with `UnknownRustMessage`.

### Existing PHP jobs and broadcast events

A route moved to Rust often dispatches jobs or broadcasts events that already exist in PHP. Generate a Rust builder for each class instead of writing a handler:

```sh
php artisan oxidize:jobs "App\Jobs\SendWelcome" "App\Events\WalletBalanceUpdated"
php artisan oxidize:jobs "App\Jobs\SendWelcome" --check   # exits with 1 when a class changed since
```

It writes `src/php_jobs/send_welcome.rs` and `src/php_jobs/wallet_balance_updated.rs` in the Rust app (`--path` for another directory) and declares them in `src/php_jobs/mod.rs`. Add `mod php_jobs;` to `src/main.rs` once. Then:

```rust
use crate::php_jobs::send_welcome::SendWelcome;
use crate::php_jobs::wallet_balance_updated::WalletBalanceUpdated;

SendWelcome::new(user.id, "Ada")                // a model parameter takes its key
    .delay(Duration::from_secs(30))             // optional, ->delay()
    .on_queue("emails")                         // optional, ->onQueue()
    .dispatch()
    .await?;

WalletBalanceUpdated::new(42, 1500, -100, "entry_fee")
    .to_others(socket_id)                       // optional, ->toOthers() with X-Socket-ID
    .dispatch()
    .await?;
```

The PHP worker runs the job's own `handle()`, or broadcasts the event, exactly as if PHP had dispatched it: `oxidize:jobs` runs the class through Laravel's own dispatcher while generating, so `$tries`, `$backoff`, `$timeout`, the queue attributes and `broadcastQueue` all come from PHP. Models travel as PHP's `ModelIdentifier` (no loaded relations). The `broadcast()` path runs: the event's other listeners don't. Run the command again whenever the PHP class changes, and keep `--check` in CI.

The generator refuses, with the reason, what it can't reproduce from Rust: constructors with code or non-promoted parameters, parameters that aren't `int`, `float`, `string`, `bool`, `array`, an enum or a concrete model, `tries()`/`backoff()`/`retryUntil()`/`displayName()`/`broadcastWhen()`/`broadcastQueue()` methods, unique, encrypted and debounced jobs, `ShouldBroadcastNow`, and mailables and notifications. Dispatch those from PHP, through `to_php` and a handler.

### Horizon

When the PHP app runs Horizon, Rust's pushes on the redis queue show up on its dashboard: the manifest says where Horizon keeps its jobs (`horizon.prefix`, `horizon.use`), and `to_php` writes them there as Horizon's own push does. Rerun `php artisan oxidize:manifest` after installing Horizon. Without a manifest, set `OXIDIZE_HORIZON_PREFIX` (and `OXIDIZE_HORIZON_CONNECTION` when `horizon.use` isn't `default`); an empty `OXIDIZE_HORIZON_PREFIX` turns it off. The database queue has no Horizon.

Verify: dispatch from Rust, then `app(Laravel\Horizon\Contracts\JobRepository::class)->countPending()` in `php artisan tinker` counts it before the worker runs.

## PHP to Rust

In PHP:

```php
Oxidize::toRust('search.reindex', ['category' => 'mugs']);            // returns the message ID
Oxidize::toRust('search.reindex', $payload, queue: 'search', delay: 60);
```

In Rust, route the name to an ordinary job in `src/app.rs`:

```rust
providers.add(oxidize_laravel::from_php::<ReindexProducts>("search.reindex"));
```

```rust
use laravel::queue::{Queueable, job};

#[derive(Queueable)]
pub struct ReindexProducts {
    pub category: String,
}

#[job(name = "search.reindex-products", tries = 3)]
impl ReindexProducts {
    async fn handle(self) -> laravel::Result<()> { /* ... */ Ok(()) }
}
```

The payload is deserialized into the job's fields. PHP stores the message in the `oxidize_messages` table or the `oxidize:messages:{queue}` Redis list (`config('oxidize.rust_queue')`), and the Rust worker reads it through the `oxidize` queue connection: `laravel queue:work oxidize`. `php artisan oxidize:dev` starts that worker. The job's own `tries`, `backoff` and `timeout` apply, and failures land in `oxidize_failed_jobs`.

## Setup to check

- `php artisan migrate` in the PHP app creates `oxidize_messages` and `oxidize_failed_jobs` (the package ships the migration); `oxidize:install` offers to create them. Until `oxidize_messages` exists, the Rust worker logs one warning and waits.
- The Rust app has `DB_QUEUE_FAILED_TABLE=oxidize_failed_jobs` and `QUEUE_CONNECTION=sync` in `rust/.env` (`oxidize:install` sets both), so its own jobs never land in PHP's `jobs` table.
- Production runs both workers: PHP's as before, and `laravel queue:work oxidize` for the Rust app.

## Rules

- Name messages by what happened or what to do, with a dot namespace: `orders.confirmation`, `search.reindex`. The name is the contract between the apps, so don't rename it without handling both names during the deploy.
- Payloads are JSON: IDs, strings, numbers, arrays. Send IDs and let the handler load fresh rows, not whole models.
- Handlers must tolerate running twice. Workers retry on failure and after crashes.
- `Oxidize::toRust` inside a database transaction writes the message right away, before the commit. Call it after the commit (`DB::afterCommit`) when the Rust job reads the rows you're writing.
- Not bridged: batches, chains, job middleware, and results flowing back. Send a second message the other way for a reply.

## Debugging

- A message from Rust never runs: is a PHP worker running on the connection and queue `to_php` used? Is the handler registered in a provider that boots in the worker? `php artisan queue:failed` shows `UnknownRustMessage` for a missing handler.
- A message from PHP never runs: is `laravel queue:work oxidize` running, and does the PHP `oxidize.rust_queue` driver match the Rust app's (`php artisan oxidize:doctor` compares them)? Unknown names fail in Rust as `oxidize.unhandled-php-message` with the reason in `oxidize_failed_jobs`.
