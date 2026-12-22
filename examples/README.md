# Workshop shop demo

Run from the `examples` directory:

```sh
docker compose up
```

Open [the shop](http://localhost:8080). MySQL starts empty on the first run. A PHP migration container creates the schema and seeds 50,000 products before the web apps start.

1. Sign in as `buyer@example.com` with `oxidize-demo`. The retail account `retail@example.com` uses the same password.
2. Add a product to your cart. Open **Search** and try `Bolt`. Rust reads the PHP cart and applies the trade account's 15% discount to net prices.
3. Choose **Ask for a quote**. Rust enqueues a PHP job in Redis. The PHP worker looks up the buyer and product, then sends the quote to [Mailpit](http://localhost:8025).

4. Open **Assistant** and ask "Do you have bolts?". Then choose **Rust** under the conversation and ask "Which one is the cheapest?". Rust answers from the search PHP ran, and PHP goes on from Rust's answer.

The assistant's model is `fake-llm/server.mjs`, a small stand-in that always answers the same way, so the demo needs no API key. To use a real one, such as Ollama, change `OPENAI_COMPATIBLE_URL` and `OPENAI_COMPATIBLE_MODEL` for PHP and `OLLAMA_URL` and `OLLAMA_MODEL` for Rust in `docker-compose.yml`.

The demo publishes its HTTP, Redis, and Mailpit ports on loopback. If port 8080 is occupied, run `SHOP_PORT=18082 docker compose up` and open port 18082. The Compose file contains fixed local demo credentials.

| Request | App |
| --- | --- |
| `GET /search` | Rust with MiniJinja |
| `GET /search/api?q=Bolt` | Rust JSON |
| `POST /search/{id}/quote` | Rust verifies the PHP session and CSRF token, then enqueues the request |
| `POST /assistant/rust` | Rust answers in the conversation PHP stores, as an event stream |
| `POST /assistant/php` | The same answer from `laravel/ai` in PHP |
| `GET /catalog/api?q=Bolt` | Equivalent PHP JSON search |
| Login, logout, cart, catalog home, and the assistant's page | PHP |

See [routing.md](../docs/routing.md) for reverse proxy recipes.

## Open chats

A streamed AI answer mostly waits for the model. PHP-FPM keeps a worker for each open answer and makes the next customer wait for a free one. Rust keeps a task. `scripts/benchmark-chat.mjs` opens chats within 2 seconds, each with a catalog search and an answer of about 6 seconds, and measures the time to the first word.

```sh
FPM_WORKERS=100 TOKEN_DELAY_MS=250 docker compose up --detach --wait
CHATS="100 200 500 2000" node ../scripts/benchmark-chat.mjs
```

### Measured on 2026-12-22

Docker Desktop 29 on an Apple M5, with 8 vCPUs and 7.65 GiB assigned to Docker. The PHP container and the Rust container had 2 CPUs and 512 MB each. PHP-FPM 8.4.29 ran 100 workers. A chat counts as answered when it ends within 60 seconds.

| Open chats | App | Answered | First word p50 | First word p95 | Memory |
| ---: | --- | ---: | ---: | ---: | ---: |
| 100 | PHP | 100 | 0.61 s | 0.61 s | 289 MiB |
| 100 | Rust | 100 | 0.60 s | 0.61 s | 41 MiB |
| 200 | PHP | 200 | 6.49 s | 6.52 s | 290 MiB |
| 200 | Rust | 200 | 0.60 s | 0.61 s | 63 MiB |
| 500 | PHP | 500 | 13.65 s | 26.77 s | 291 MiB |
| 500 | Rust | 500 | 0.60 s | 0.60 s | 116 MiB |
| 2,000 | PHP | 800 | 28.11 s | 48.86 s | 292 MiB |
| 2,000 | Rust | 2,000 | 0.60 s | 0.62 s | 396 MiB |

A second run differed by at most 0.2 seconds and 7 MiB, and MySQL held every answer Rust gave in both. With as many workers as chats, PHP is as fast as Rust: the first word waits for the model in both. More workers would fit in the memory, and each one adds a chat. Octane and FrankenPHP weren't measured.

## Search benchmark

With the stack running, run `../scripts/benchmark-search.sh`. It compares the full guest JSON bodies before measuring sequentially with `oha`. Set `SHOP_PORT`, `PHP_URL`, `RUST_URL`, `CONNECTIONS`, or `DURATION` to change the endpoints and load. The defaults use 8 connections and a 10-second measurement after a 2-second warm-up.

### Measured on 2026-12-01

Docker Desktop on an Apple M5, with 8 vCPUs and 7.65 GiB assigned to Docker. The Compose stack used Caddy 2.11.9, PHP-FPM 8.4.28 behind Nginx, a Rust 1.99 release build, and MySQL 8.4.13 with 50,000 rows. The client was oha 1.17.0 on the host.

```sh
SHOP_PORT=18082 ../scripts/benchmark-search.sh
```

All runs used the guest query `q=Bolt` and returned the same 24 products. They include proxying, application middleware, querying MySQL, and encoding JSON. PHP ran its normal web session middleware.

| Run | Backend | HTTP 200 | Requests/s | p50 (ms) | p95 (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | PHP | 11,741 | 1,173.1 | 6.75 | 9.45 |
| 1 | Rust | 66,280 | 6,626.1 | 1.15 | 1.79 |
| 2 | PHP | 9,630 | 962.2 | 8.32 | 11.17 |
| 2 | Rust | 64,556 | 6,454.2 | 1.18 | 1.86 |
| 3 | PHP | 10,477 | 1,046.7 | 7.37 | 10.78 |
| 3 | Rust | 66,406 | 6,639.4 | 1.15 | 1.80 |
