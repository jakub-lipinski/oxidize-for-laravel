# Route one path to Rust

You don't need to write these rules by hand. `php artisan oxidize:proxy nginx|caddy|traefik` generates them from the Rust app's routes; see [Level 3: Production](level-3-production.md#generate-the-proxy-rules). This page shows the hand-written rules for the demo shop, and what each one does.

Use one public origin for the shop. PHP serves login, cart, and the rest of the site. Rust serves `/search`, `/search/api`, the quote form posted under `/search/{id}/quote`, and the assistant's answers at `/assistant/rust`. Preserve the path, query string, method, and cookies at the proxy.

Set the same public `APP_URL` for both apps. Configure Oxidize with PHP's encryption key, session cookie name, and Redis settings. Use a distinct cookie name for Rust's own session. PHP owns the shared schema. Keep Rust migrations on a separate database or schema.

## Caddy

```caddyfile
shop.example.com {
    @rust path /search /search/* /assistant/rust
    handle @rust {
        reverse_proxy shop-rust:8000 {
            transport http {
                keepalive 60s
            }
        }
    }

    handle {
        reverse_proxy shop-php:80
    }
}
```

`handle` leaves the URI intact. Laravel Rust closes a connection after 75 idle seconds (`SERVER_IDLE_TIMEOUT`), and Caddy would keep it for two minutes, so `keepalive 60s` closes it on Caddy's side first. Otherwise a request can go out on a connection Rust is closing and get a 502. When moving the route back to PHP in the demo, remove the Rust block. PHP implements the same search routes. [Caddy handle reference](https://caddyserver.com/docs/caddyfile/directives/handle)

## Nginx

Put these locations in the server block for your public domain. Set the forwarded headers at server scope so all the locations inherit them. Configure your TLS listener and certificates for production.

```nginx
proxy_set_header Host $http_host;
proxy_set_header X-Forwarded-Proto $scheme;
proxy_set_header X-Forwarded-For $remote_addr;

location = /search {
    proxy_pass http://shop-rust:8000;
}
location ^~ /search/ {
    proxy_pass http://shop-rust:8000;
}
location = /assistant/rust {
    proxy_pass http://shop-rust:8000;
}
location / {
    proxy_pass http://shop-php:80;
}
```

An AI answer arrives word by word as an event stream. Laravel Rust sends `X-Accel-Buffering: no` with it, so Nginx passes each word on. `laravel/ai` in PHP doesn't, so either send the header yourself, as the demo's `AssistantController` does, or turn off `fastcgi_buffering` for that path. Caddy doesn't buffer event streams.

The absence of a URI in `proxy_pass` preserves the request path. Configure upstream proxy trust for the actual proxy addresses if the applications need forwarded request metadata. [Nginx proxy module reference](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_pass)

## Laravel Cloud

Cloud has no routing by path between applications. A Cloudflare Worker in front of both does the same job; see [Laravel Cloud](laravel-cloud.md).
