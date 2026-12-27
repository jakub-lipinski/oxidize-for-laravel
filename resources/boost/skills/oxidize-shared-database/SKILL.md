---
name: oxidize-shared-database
description: Works with the database the Laravel PHP app and the Laravel Rust app share under Oxidize, generating Rust models from PHP tables with php artisan oxidize:import and keeping them in sync with PHP migrations. Use when adding or changing a table or column, creating Rust models for existing tables, writing queries in Rust against PHP data, or when Rust models drift from the schema.
---

# The shared database

The PHP app owns the schema. Every table and column change is a PHP migration, and the Rust models follow it.

## Never in the Rust app

- `laravel migrate`, `migrate:fresh`, `migrate:rollback`, `db:seed` or `db:wipe` against the shared database. Both frameworks record migrations in a table named `migrations` and use the same filenames for the default ones, so Rust would see PHP's history as its own, or create its own versions of PHP's tables.
- `ai::tables!()` or `auth::tokens_table!()` in a Rust migration. Their tables have the names PHP's `laravel/ai` and Sanctum use, with other columns.
- Rust migrations for tables PHP uses. If the Rust app needs tables of its own, give it its own database or PostgreSQL schema and select it with `migrate --database=<connection>`.
- Rust's database session, cache or queue drivers on the shared database. `oxidize:install` sets `SESSION_DRIVER=cookie`, `CACHE_STORE=memory` and `QUEUE_CONNECTION=sync` in `rust/.env` for that reason.

## Generating models from PHP tables

Run in the PHP app (in `rust/`, the same commands work as `laravel oxidize:import ...`):

```sh
php artisan oxidize:import products categories   # selected tables
php artisan oxidize:import --all                  # every table with a usable key
php artisan oxidize:import --all --check          # exit 1 when a model drifted from the schema (CI)
php artisan oxidize:import orders --force         # replace a model that differs
php artisan oxidize:import --connection=reporting invoices
```

It writes `src/models/<model>.rs` from the live schema (SQLite, MySQL/MariaDB or PostgreSQL): `#[model(table = "...")]`, field types with exact decimals and nullability, `#[column("...")]` where names differ, and `belongs_to` relations from foreign keys (and from `*_id` columns that match a table with an `id` key). IDs and the foreign keys that point to them are `u64` on every database, like the starter `User`. Fortify's `two_factor_secret` and `two_factor_recovery_codes` are left out of the user model's JSON. Then declare each new module, and any module it references, in `src/models/mod.rs`. The import runs inside the Rust app, so fix compile errors before the next one.

Treat generated files as a starting point you own: add `has_many` relations, policies and factories next to the model, following the Rust app's `database-and-models` skill. Re-run with `--check` after every PHP migration.

What it can't do, so check by hand:

- Models that differ are reported and kept unless you pass `--force`. `--all` keeps models it did not write, such as the starter `User`.
- Tables with composite, missing or unsupported keys are skipped (reported by `--all`).
- Laravel's SQLite schema builder stores JSON as `TEXT`, so those columns import as `String`.
- PostgreSQL enums import as `String` with a TODO.
- SQLite numeric affinity can lose decimal precision before Rust reads it.

## Changing the schema

1. Write the PHP migration (`php artisan make:migration`) and run it in the PHP app.
2. Update the PHP model, factories and tests.
3. `php artisan oxidize:import <table> --force`, then review the diff against your hand edits.
4. Deploy so both apps tolerate both schemas: add columns as nullable or with defaults first, ship both apps, and drop or tighten later. During a deploy the old Rust binary still runs against the new schema.

## Writing from Rust

Rust can insert and update PHP tables through its models or `db::table(..)`. Keep in mind what PHP would have done that Rust doesn't:

- Eloquent events, observers, model casts and mutators don't run. Write the stored form PHP's casts expect (JSON text, enum values, `Y-m-d H:i:s` timestamps).
- Set `created_at` and `updated_at` yourself when the PHP model uses timestamps.
- Cache entries PHP keeps for those rows won't be invalidated. When a write needs PHP side effects, send a message to PHP with `to_php(..)` instead (the `oxidize-queue-bridge` skill).

## Tests

Rust tests must never touch the shared database. Point them at an in-memory or throwaway database in the Rust app's testing setup (for example `("DATABASE_URL", "sqlite::memory:")` in `with_envs`), because `refresh_database()` otherwise uses the `.env` database.
