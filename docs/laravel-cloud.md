# Laravel Cloud

Laravel Cloud runs both frameworks, but each Cloud application has one runtime and its own domain. So an app with Oxidize becomes two Cloud applications from one repository, with a Cloudflare Worker that sends the Rust paths to the second one.

**What was tested.** The setup below ran locally, on fresh apps with Cloud's settings and a stand-in for its edge and the Worker: Rust recognized the user PHP had logged in. It hasn't run on a real Cloud account yet, so try it on a staging environment first, and please [open an issue](https://github.com/jakub-lipinski/oxidize-for-laravel/issues) with what you find.

## The two applications

[Create two applications from the same repository](https://laravel.com/cloud/docs/monorepos), in the same region:

| | PHP | Rust |
| --- | --- | --- |
| Root directory | `/` | `rust` |
| Domain | `example.com` | `rust.example.com` |
| Database and cache | attached | the same ones attached |

`example.com` needs your own Cloudflare zone in front of it, because the Worker runs there.

## The manifest

Rust reads PHP's settings from `rust/oxidize.json`, which Git ignores, so a Cloud build of `rust/` doesn't have it and every visitor would be a guest. Commit one made with the Cloud settings under another name instead. It holds no secrets.

1. In the PHP environment, open **Commands** and run:

   ```sh
   php artisan oxidize:manifest --path=/tmp/oxidize.json && cat /tmp/oxidize.json
   ```

2. Commit the output as `rust/oxidize.production.json`.
3. Add this to the PHP environment's deploy commands, so the deployment's output tells you when the file is out of date:

   ```sh
   php artisan oxidize:manifest --check --path=rust/oxidize.production.json || true
   ```

   A Laravel update changes the manifest too, which is why the command shouldn't stop the deployment.

## The Rust environment

Set these variables in the Rust application:

| Variable | Value | Why |
| --- | --- | --- |
| `APP_KEY` | the PHP app's key | Cloud gives each application its own key, and Rust can't read PHP's cookies with another one. |
| `APP_URL` | `https://example.com` | The public domain. With the Rust app's own domain here, forwarded requests get a 400. |
| `OXIDIZE_MANIFEST` | `oxidize.production.json` | The committed manifest. |
| `OXIDIZE_REDIS_URL` | `${REDIS_URL}` | Only with sessions, cache or queues in Redis: the attached cache's address and password. |
| `SESSION_DRIVER` | `cookie` | Rust's own session, kept away from PHP's. |
| `CACHE_STORE` | `memory` | As above. `PhpCache` still uses PHP's store. |
| `QUEUE_CONNECTION` | `sync` | As above. |

Set the last three yourself: when you attach a database or a cache, Cloud suggests values that would put Rust's data into the tables PHP owns.

Then turn off the deploy command `migrate --force`, which Cloud enables in the Rust application when you attach a database. PHP owns the schema, and Rust's migrations have the same names as PHP's.

In `rust/Cargo.toml`, enable the features for what you attached, such as `database-mysql` and `redis`, on both `laravel-rust` and `oxidize-laravel`. Cloud's caches accept only TLS connections, which Oxidize supports since 0.7.

## The Worker

Give this Worker the route `example.com/*` in Cloudflare:

```js
// The paths your Rust app serves. `php artisan oxidize:proxy caddy` lists them.
const rust = [/^\/search(\/|$)/];

export default {
    async fetch(request) {
        const url = new URL(request.url);
        if (!rust.some((path) => path.test(url.pathname))) {
            return fetch(request);
        }

        const headers = new Headers(request.headers);
        headers.set('X-Forwarded-Host', url.host);
        url.hostname = 'rust.example.com';

        return fetch(new Request(new Request(url, request), { headers, redirect: 'manual' }));
    },
};
```

To move a route back to PHP, take its path out of the list.

## Queues

- Cloud's managed queues don't read PHP's `jobs` table or its Redis lists. For jobs sent with `to_php()`, add a worker to the PHP application that runs `php artisan queue:work database` (or `redis`).
- For messages from PHP to Rust, add a worker to the Rust application that runs `<binary> queue:work oxidize`. The binary has the name of the package in `rust/Cargo.toml`.

## What to watch for

- **Rate limits by IP address.** Behind the Worker, Rust sees an address of Cloudflare's instead of the visitor's, so `PhpThrottle` would count all guests together. Limits by user aren't affected. Keep routes with guest limits in PHP.
- **Vite assets.** `/build` on the shared domain belongs to PHP. If Rust pages load their own assets, build them to another path and add it to the Worker's list, or load them from a CDN with `ASSET_URL`.
- **The doctor.** Run `php artisan oxidize:doctor --url=https://example.com --rust-url=https://rust.example.com` from the PHP environment's commands after a deployment. It expects the Rust app on the same machine, so the toolchain and manifest areas fail there, and so can the database one. Look at the session, auth, cache and proxy areas.
