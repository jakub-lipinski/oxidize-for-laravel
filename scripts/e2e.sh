#!/usr/bin/env bash
# End-to-end check that Rust reads the sessions the real PHP app writes.
#
# For each session driver (database on SQLite, redis, file, cookie) this starts
# examples/shop-php and drives it with curl, running crates/oxidize-laravel/tests/e2e.rs with the
# cookie jar after each step:
#   1. PHP logs a user in with "remember me". Rust reads the session, PhpAuth lets the user in
#      (also with only the remember-me cookie), PhpCsrf accepts the PHP token and rejects a wrong
#      one, and Rust writes to the session (OXIDIZE_SESSION_WRITES=true).
#   2. PHP reads back what Rust wrote.
#   3. PHP changes the password: PhpAuth turns the user away.
#   4. PHP logs a user in and out: PhpAuth turns them away.
#
# Then the queue bridge, existing PHP jobs, Horizon, the cache with its locks and rate limits, and
# a laravel/ai conversation that both apps answer in.
#
# Needs php (with pdo_sqlite and redis), composer, curl, cargo and node (for the demo's stand-in
# language model). Redis: uses the server at
# E2E_REDIS_HOST:E2E_REDIS_PORT (default 127.0.0.1:6379) when one answers, otherwise starts the
# `redis` service from examples/docker-compose.yml and stops it afterwards.
#
#   scripts/e2e.sh                 # every driver
#   scripts/e2e.sh cookie file     # some drivers
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
shop="$root/examples/shop-php"
compose="$root/examples/docker-compose.yml"
drivers=("$@")
[ ${#drivers[@]} -gt 0 ] || drivers=(database redis file cookie)
transports=(database redis)

redis_host=${E2E_REDIS_HOST:-127.0.0.1}
redis_port=${E2E_REDIS_PORT:-6379}
php_port=${E2E_PHP_PORT:-8091}
work=$(mktemp -d)
server_pid=""
model_pid=""
started_redis=false

cleanup() {
    [ -z "$server_pid" ] || kill "$server_pid" 2>/dev/null || true
    [ -z "$model_pid" ] || { kill "$model_pid"; wait "$model_pid"; } 2>/dev/null || true
    if $started_redis; then docker compose -f "$compose" stop redis >/dev/null 2>&1 || true; fi
    rm -rf "$work"
}
trap cleanup EXIT

log() { printf '\n==> %s\n' "$*"; }

redis_answers() {
    (exec 3<>"/dev/tcp/$redis_host/$redis_port" && printf 'PING\r\n' >&3 && head -c 5 <&3 | grep -q PONG) 2>/dev/null
}

if ! redis_answers; then
    log "No Redis at $redis_host:$redis_port, starting the docker compose service"
    docker compose -f "$compose" up -d redis
    started_redis=true
    for _ in $(seq 1 30); do redis_answers && break; sleep 1; done
    redis_answers || { echo "Redis didn't come up" >&2; exit 1; }
fi

[ -d "$shop/vendor" ] || (cd "$shop" && composer install --no-interaction --no-progress)

# The PHP app's settings, passed only to PHP so the Rust app keeps its own (and its own key).
# Real environment variables win over shop-php's .env.
app_name="Oxidize Shop"
app_key="base64:$(php -r 'echo base64_encode(random_bytes(32));')"
if [ -n "${E2E_MYSQL_URL:-}" ]; then
    database_url="$E2E_MYSQL_URL"
    doctor_url="$database_url"
    database_env=(DB_CONNECTION=mysql "DB_URL=$database_url")
else
    database="$work/database.sqlite"
    touch "$database"
    database_url="sqlite://$database"
    doctor_url="${database_url}?mode=ro"
    database_env=(DB_CONNECTION=sqlite "DB_DATABASE=$database")
fi
features=ai,database-sqlite,database-mysql
php_env=(
    APP_ENV=local APP_DEBUG=true OXIDIZE_E2E_ROUTES=true "APP_NAME=$app_name" "APP_KEY=$app_key"
    "${database_env[@]}"
    REDIS_CLIENT=phpredis "REDIS_HOST=$redis_host" "REDIS_PORT=$redis_port"
    CACHE_STORE=array QUEUE_CONNECTION=sync LOG_CHANNEL=stderr
)

if [ -n "${E2E_MYSQL_URL:-}" ]; then
    (cd "$shop" && env "${php_env[@]}" php -r '
        require "vendor/autoload.php";
        $app = require "bootstrap/app.php";
        $app->make(Illuminate\Contracts\Console\Kernel::class)->bootstrap();
        if (Illuminate\Support\Facades\Schema::getTables() !== []) {
            fwrite(STDERR, "E2E_MYSQL_URL must point to an empty test database.\n");
            exit(1);
        }')
fi

log "Migrating the test database for shop-php"
(cd "$shop" && env "${php_env[@]}" php artisan migrate --force --no-interaction >/dev/null)

log "Building the Rust test and shop-rust"
(cd "$root" && cargo test -p oxidize-laravel --features "$features" --test e2e --no-run --quiet)
(cd "$root" && cargo build --quiet -p shop-rust)

# Runs crates/oxidize-laravel/tests/e2e.rs in a mode, with the PHP app's settings.
rust() {
    local mode=$1 driver=$2 jar=$3 expected=$4
    local variables=(
        "E2E_MODE=$mode"
        "E2E_COOKIE_JAR=$jar"
        "E2E_EXPECTED=$expected"
        "OXIDIZE_APP_KEY=$app_key"
        "OXIDIZE_APP_NAME=$app_name"
        "E2E_DRIVER=$driver"
        "OXIDIZE_SESSION_DRIVER=$driver"
        "OXIDIZE_SESSION_FILES=$shop/storage/framework/sessions"
        "OXIDIZE_SESSION_WRITES=true"
        "OXIDIZE_LOGIN_URL=http://127.0.0.1:$php_port/login"
        "OXIDIZE_REDIS_HOST=$redis_host"
        "OXIDIZE_REDIS_PORT=$redis_port"
        "DATABASE_URL=$database_url"
    )
    [ -z "${E2E_COOKIE_OUT:-}" ] || variables+=("E2E_COOKIE_OUT=$E2E_COOKIE_OUT")

    (cd "$root" && env "${variables[@]}" \
        cargo test -p oxidize-laravel --features "$features" --test e2e --quiet -- --ignored --nocapture)
}

# GETs a shop-php e2e route with curl, failing loudly when it doesn't return JSON.
php_get() {
    local path=$1 out=$2
    shift 2
    if ! curl -sSf "$@" -o "$out" "http://127.0.0.1:$php_port$path" || ! grep -q '^{' "$out"; then
        cat "$out" >&2 2>/dev/null || true
        cat "$work/server.log" >&2
        exit 1
    fi
}

# Asserts a PHP expression over the decoded JSON file in $json.
php_assert() {
    local json=$1 expression=$2 message=$3
    # one($list, $text): exactly one entry contains $text, in whatever order the workers ran...
    php -r 'function one(array $list, string $text): bool { return count(array_filter($list, fn ($entry) => str_contains($entry, $text))) === 1; }
        $json = json_decode(file_get_contents($argv[1]), true); exit(('"$expression"') ? 0 : 1);' "$json" \
        || { echo "FAILED: $message: $(cat "$json")" >&2; exit 1; }
    echo "PHP: $message"
}

# Starts shop-php with extra environment variables, like `artisan serve`: the built-in server
# runs from public/ with Laravel's router script.
start_php() {
    (cd "$shop/public" && exec env "${php_env[@]}" "$@" php -S "127.0.0.1:$php_port" \
        ../vendor/laravel/framework/src/Illuminate/Foundation/resources/server.php) >"$work/server.log" 2>&1 &
    server_pid=$!
    for _ in $(seq 1 50); do curl -s -o /dev/null "http://127.0.0.1:$php_port/up" && break; sleep 0.1; done
}

stop_php() {
    kill "$server_pid"; wait "$server_pid" 2>/dev/null || true; server_pid=""
}

for driver in "${drivers[@]}"; do
    log "$driver: starting shop-php"
    start_php "SESSION_DRIVER=$driver"

    log "$driver: logged in on PHP, checking the Rust side"
    php_get /e2e/login "$work/$driver-login.json" -c "$work/$driver.cookies"
    E2E_COOKIE_OUT="$work/$driver-after-rust.cookie" \
        rust signed-in "$driver" "$work/$driver.cookies" "$work/$driver-login.json"

    log "$driver: PHP reads what Rust wrote"
    php_get /e2e/session "$work/$driver-session.json" -H "Cookie: $(cat "$work/$driver-after-rust.cookie")"
    php_assert "$work/$driver-session.json" '$json["user_id"] === 1' "still logged in after the Rust write"
    php_assert "$work/$driver-session.json" '$json["cart"]["coupon"] === "RUST10" && count($json["cart"]["items"]) === 2' "cart.coupon from Rust, items kept"
    php_assert "$work/$driver-session.json" '$json["status"] === "Coupon applied from Rust" && $json["flash_new"] === ["status"]' "the status Rust flashed"
    php_assert "$work/$driver-session.json" '$json["visits"] === null' "visits, which Rust forgot"

    log "$driver: password changed on PHP"
    php_get /e2e/password "$work/$driver-password.json" -b "$work/$driver.cookies"
    E2E_COOKIE_OUT="$work/$driver-after-guest.cookie" \
        rust signed-out "$driver" "$work/$driver.cookies" "$work/$driver-login.json"
    php_get /e2e/session "$work/$driver-intended.json" -H "Cookie: $(cat "$work/$driver-after-guest.cookie")"
    php_assert "$work/$driver-intended.json" '$json["intended"] === "http://localhost/account"' "url.intended from the Rust redirect"

    log "$driver: logged out on PHP"
    php_get /e2e/login "$work/$driver-login-2.json" -c "$work/$driver-2.cookies"
    php_get /e2e/logout "$work/$driver-logout.json" -b "$work/$driver-2.cookies" -c "$work/$driver-2.cookies"
    E2E_COOKIE_OUT="$work/$driver-after-logout.cookie" \
        rust signed-out "$driver" "$work/$driver-2.cookies" "$work/$driver-login-2.json"
    php_get /e2e/session "$work/$driver-after-logout.json" -H "Cookie: $(cat "$work/$driver-after-logout.cookie")"
    php_assert "$work/$driver-after-logout.json" '$json["user_id"] === null && $json["intended"] === "http://localhost/account"' "logged out, with url.intended from the Rust redirect"

    stop_php
done

doctor_secret=$(php -r 'echo bin2hex(random_bytes(32));')
doctor() {
    local transport=$1
    shift
    (cd "$root/examples/shop-rust" && env \
        OXIDIZE_HANDSHAKE_URL="http://127.0.0.1:$php_port/oxidize/handshake" \
        "OXIDIZE_HANDSHAKE_SECRET=$doctor_secret" \
        "OXIDIZE_APP_KEY=$app_key" "OXIDIZE_APP_NAME=$app_name" \
        "OXIDIZE_SESSION_DRIVER=$transport" OXIDIZE_SESSION_COOKIE=oxidize-doctor \
        "OXIDIZE_PHP_QUEUE_CONNECTION=$transport" "OXIDIZE_RUST_QUEUE_DRIVER=$transport" \
        "OXIDIZE_REDIS_URL=redis://$redis_host:$redis_port" \
        "DATABASE_URL=$doctor_url" "$@" \
        cargo run --quiet -p shop-rust -- oxidize:doctor)
}

# The queue bridge, over each transport: Rust queues jobs that PHP's own `queue:work` runs, and
# PHP sends messages that the Rust app's `queue:work oxidize` runs, with retries and failures on
# both sides.
for transport in "${transports[@]}"; do
    log "queue over $transport: Rust → PHP"
    (cd "$shop" && env "${php_env[@]}" php artisan tinker --execute '
        foreach (["order_confirmations", "failed_jobs", "jobs", "search_reindexes", "oxidize_failed_jobs", "oxidize_messages"] as $table) {
            Illuminate\Support\Facades\DB::table($table)->delete();
        }' >/dev/null)

    (cd "$root" && env \
        E2E_MODE=to-php \
        OXIDIZE_PHP_QUEUE_CONNECTION="$transport" \
        OXIDIZE_SESSION_DRIVER=cookie \
        OXIDIZE_APP_KEY="$app_key" \
        OXIDIZE_APP_NAME="$app_name" \
        OXIDIZE_REDIS_HOST="$redis_host" \
        OXIDIZE_REDIS_PORT="$redis_port" \
        DATABASE_URL="$database_url" \
        cargo test -p oxidize-laravel --features "$features" --test e2e --quiet -- --ignored --nocapture)
    (cd "$shop" && env "${php_env[@]}" "QUEUE_CONNECTION=$transport" LOG_CHANNEL=null php artisan queue:work --stop-when-empty --sleep=0 --tries=1 2>/dev/null)

    log "queue over $transport: PHP → Rust"
    (cd "$shop" && env "${php_env[@]}" "OXIDIZE_RUST_QUEUE_DRIVER=$transport" php artisan tinker --execute '
        Oxidize\Facades\Oxidize::toRust("search.reindex", ["category" => "mugs"]);
        Oxidize\Facades\Oxidize::toRust("search.reindex", ["category" => "flaky", "fail_times" => 1]);
        Oxidize\Facades\Oxidize::toRust("search.reindex", ["category" => "down", "fail_times" => 9]);
        Oxidize\Facades\Oxidize::toRust("search.unknown", []);' >/dev/null)
    (cd "$root" && env \
        APP_KEY="$app_key" \
        OXIDIZE_APP_KEY="$app_key" \
        OXIDIZE_APP_NAME="$app_name" \
        OXIDIZE_SESSION_DRIVER=cookie \
        OXIDIZE_RUST_QUEUE_DRIVER="$transport" \
        OXIDIZE_REDIS_HOST="$redis_host" \
        OXIDIZE_REDIS_PORT="$redis_port" \
        DB_QUEUE_FAILED_TABLE=oxidize_failed_jobs \
        DATABASE_URL="$database_url" \
        cargo run --quiet -p shop-rust -- queue:work oxidize --stop-when-empty --sleep=0)

    start_php "SESSION_DRIVER=$transport" SESSION_COOKIE=oxidize-doctor "QUEUE_CONNECTION=$transport" \
        "OXIDIZE_RUST_QUEUE_DRIVER=$transport" "OXIDIZE_HANDSHAKE_SECRET=$doctor_secret"
    php_get /e2e/queue-state "$work/queue-$transport.json"

    log "doctor over $transport"
    doctor "$transport" | tee "$work/doctor-$transport.log"
    grep -q '^WARN Both apps point at the same migrations table' "$work/doctor-$transport.log"
    if [ "$transport" = redis ]; then
        if doctor "$transport" OXIDIZE_REDIS_PREFIX=wrong-prefix >"$work/doctor-mismatch.log"; then
            echo "Doctor accepted a mismatched Redis prefix." >&2
            exit 1
        fi
        grep -q '✗ Redis prefixes' "$work/doctor-mismatch.log"
    else
        wrong_key=$(php -r 'echo "base64:".base64_encode(random_bytes(32));')
        if doctor "$transport" "OXIDIZE_APP_KEY=$wrong_key" >"$work/doctor-mismatch.log"; then
            echo "Doctor accepted a mismatched APP_KEY." >&2
            exit 1
        fi
        grep -q '✗ PHP APP_KEY and cipher' "$work/doctor-mismatch.log"
    fi
    stop_php
    state="$work/queue-$transport.json"
    php_assert "$state" '$json["confirmations"] === [["order_id" => 1, "attempt" => 1], ["order_id" => 2, "attempt" => 2]]' "PHP ran Rust's messages, retrying one into success"
    php_assert "$state" 'count($json["failed"]) === 2 && one($json["failed"], "The mail server is down (attempt 2)")' "a message that kept failing landed in PHP's failed_jobs after its tries"
    php_assert "$state" 'one($json["failed"], "No handler is registered for the Rust message [orders.unknown]")' "an unknown message failed with a clear message"
    php_assert "$state" '$json["reindexes"] === [["category" => "mugs", "attempt" => 1], ["category" => "flaky", "attempt" => 2]]' "Rust ran PHP's messages, retrying one into success"
    php_assert "$state" 'count($json["rust_failed"]) === 2 && one($json["rust_failed"], "the search index is down (attempt 3)")' "a message that kept failing landed in oxidize_failed_jobs after tries = 3"
    php_assert "$state" 'one($json["rust_failed"], "no Rust job is routed for the PHP message `search.unknown`")' "an unknown message failed with a clear error"
    php_assert "$state" '$json["messages_left"] === 0' "no messages left behind"
done

# Existing PHP classes queued from Rust through the builders `oxidize:jobs` generated: the
# committed modules must match what the command generates now, and PHP's own worker must run
# what Rust queued (the job restores its model, the broadcast goes to the log broadcaster).
log "generated PHP job builders are up to date"
(cd "$shop" && env "${php_env[@]}" php artisan oxidize:jobs 'Oxidize\Fixtures\SyncCustomer' 'Oxidize\Fixtures\WalletBalanceUpdated' \
    --path="$root/crates/oxidize-laravel/tests/php_jobs" --check >/dev/null)
(cd "$shop" && env "${php_env[@]}" php artisan oxidize:jobs 'App\Jobs\ConfirmOrder' 'App\Events\OrderShipped' \
    --path="$root/crates/oxidize-laravel/tests/e2e_jobs" --check >/dev/null)
for transport in "${transports[@]}"; do
    log "PHP jobs over $transport: Rust → PHP"
    user_id=$(cd "$shop" && env "${php_env[@]}" php artisan tinker --execute '
        foreach (["order_confirmations", "failed_jobs"] as $table) {
            Illuminate\Support\Facades\DB::table($table)->delete();
        }
        echo App\Models\User::forceCreate(["name" => "Jobs", "email" => "jobs-'"$transport"'-".Illuminate\Support\Str::random(6)."@example.com", "password" => bcrypt("password")])->id;')
    (cd "$root" && env \
        E2E_MODE=php-jobs \
        E2E_USER_ID="$user_id" \
        OXIDIZE_PHP_QUEUE_CONNECTION="$transport" \
        OXIDIZE_DB_CONNECTION="${database_env[0]#DB_CONNECTION=}" \
        OXIDIZE_SESSION_DRIVER=cookie \
        OXIDIZE_APP_KEY="$app_key" \
        OXIDIZE_APP_NAME="$app_name" \
        OXIDIZE_REDIS_HOST="$redis_host" \
        OXIDIZE_REDIS_PORT="$redis_port" \
        DATABASE_URL="$database_url" \
        cargo test -p oxidize-laravel --features "$features" --test e2e --quiet -- --ignored --nocapture)
    (cd "$shop" && env "${php_env[@]}" "QUEUE_CONNECTION=$transport" BROADCAST_CONNECTION=log LOG_CHANNEL=null \
        php artisan queue:work --stop-when-empty --sleep=0 --tries=1 2>/dev/null)
    (cd "$shop" && env "${php_env[@]}" php artisan tinker --execute '
        echo json_encode([
            "confirmations" => Illuminate\Support\Facades\DB::table("order_confirmations")->where("order_id", 77)->pluck("email")->all(),
            "email" => App\Models\User::find('"$user_id"')->email,
            "failed" => Illuminate\Support\Facades\DB::table("failed_jobs")->count(),
            "left" => Illuminate\Support\Facades\Queue::connection("'"$transport"'")->size("default"),
        ]);') >"$work/php-jobs-$transport.json"
    php_assert "$work/php-jobs-$transport.json" '$json["confirmations"] === [$json["email"]]' "PHP ran ConfirmOrder with the user Rust named"
    php_assert "$work/php-jobs-$transport.json" '$json["failed"] === 0 && $json["left"] === 0' "PHP ran OrderShipped too, and nothing failed or was left"
done

# Horizon: with Horizon on, Rust's pushes show up on its dashboard as pending jobs, and Horizon's
# own worker events then mark them completed or failed.
log "queue over redis with Horizon: Rust → PHP"
horizon_prefix="oxidize_e2e_horizon_$RANDOM:"
horizon_env=("${php_env[@]}" E2E_HORIZON=true "HORIZON_PREFIX=$horizon_prefix" QUEUE_CONNECTION=redis)
horizon_counts='$jobs = app(Laravel\Horizon\Contracts\JobRepository::class);
    echo json_encode(["pending" => $jobs->countPending(), "completed" => $jobs->countCompleted(), "failed" => $jobs->countFailed()]);'
(cd "$shop" && env "${php_env[@]}" php artisan tinker --execute '
    foreach (["order_confirmations", "failed_jobs"] as $table) {
        Illuminate\Support\Facades\DB::table($table)->delete();
    }' >/dev/null)
(cd "$root" && env \
    E2E_MODE=to-php \
    OXIDIZE_PHP_QUEUE_CONNECTION=redis \
    OXIDIZE_HORIZON_PREFIX="$horizon_prefix" \
    OXIDIZE_SESSION_DRIVER=cookie \
    OXIDIZE_APP_KEY="$app_key" \
    OXIDIZE_APP_NAME="$app_name" \
    OXIDIZE_REDIS_HOST="$redis_host" \
    OXIDIZE_REDIS_PORT="$redis_port" \
    DATABASE_URL="$database_url" \
    cargo test -p oxidize-laravel --features "$features" --test e2e --quiet -- --ignored --nocapture)
(cd "$shop" && env "${horizon_env[@]}" php artisan tinker --execute "$horizon_counts") >"$work/horizon-pushed.json"
php_assert "$work/horizon-pushed.json" '$json === ["pending" => 4, "completed" => 0, "failed" => 0]' "Horizon lists Rust's 4 jobs as pending"
(cd "$shop" && env "${horizon_env[@]}" LOG_CHANNEL=null php artisan queue:work --stop-when-empty --sleep=0 --tries=1 2>/dev/null)
(cd "$shop" && env "${horizon_env[@]}" php artisan tinker --execute "$horizon_counts") >"$work/horizon-done.json"
php_assert "$work/horizon-done.json" '$json === ["pending" => 0, "completed" => 2, "failed" => 2]' "Horizon marked them completed or failed after the worker ran them"
(cd "$shop" && env "${horizon_env[@]}" php artisan tinker --execute '
    $redis = Illuminate\Support\Facades\Redis::connection("horizon");
    foreach ($redis->keys("*") as $key) {
        $redis->del(Illuminate\Support\Str::after($key, config("horizon.prefix")));
    }' >/dev/null)

# The PHP cache, a shared rate limit, a Sanctum token and cache locks, over each cache store: PHP
# writes, Rust reads and writes, PHP reads back.
for store in "${transports[@]}"; do
    log "cache, rate limit and token over $store"
    token=$(cd "$shop" && env "${php_env[@]}" php artisan tinker --execute '
        Illuminate\Support\Facades\Cache::store("'"$store"'")->put("e2e:from-php", ["name" => "Crab mug", "price" => 12.5, "tags" => ["mug"]], 600);
        Illuminate\Support\Facades\Cache::store("'"$store"'")->forget("e2e:from-rust");
        $limiter = new Illuminate\Cache\RateLimiter(Illuminate\Support\Facades\Cache::store("'"$store"'"));
        $limiter->clear(sha1("|203.0.113.7"));
        $limiter->hit(sha1("|203.0.113.7"), 60);
        $user = App\Models\User::forceCreate(["name" => "Token", "email" => "token-'"$store"'-".Illuminate\Support\Str::random(6)."@example.com", "password" => bcrypt("password")]);
        echo $user->createToken("e2e", ["orders:read"])->plainTextToken;')
    # PHP holds a lock for Rust to find taken. The store's default lock connection is used on
    # purpose: for redis that is `default`, not the `cache` connection the values live on.
    php_lock_owner=$(cd "$shop" && env "${php_env[@]}" php artisan tinker --execute '
        $cache = Illuminate\Support\Facades\Cache::store("'"$store"'");
        $cache->lock("e2e:lock-rust")->forceRelease();
        $lock = $cache->lock("e2e:lock-php", 60);
        $lock->forceRelease();
        if (! $lock->get()) { fwrite(STDERR, "PHP could not take its lock\n"); exit(1); }
        echo $lock->owner();')
    rust_lock_owner_file="$work/rust-lock-$store"

    (cd "$root" && env \
        E2E_MODE=shared-state \
        E2E_CACHE_STORE="$store" \
        E2E_TOKEN="$token" \
        E2E_PHP_LOCK_OWNER="$php_lock_owner" \
        E2E_RUST_LOCK_OWNER_FILE="$rust_lock_owner_file" \
        OXIDIZE_CACHE_STORE="$store" \
        OXIDIZE_DB_CONNECTION="${database_env[0]#DB_CONNECTION=}" \
        OXIDIZE_SESSION_DRIVER=cookie \
        OXIDIZE_APP_KEY="$app_key" \
        OXIDIZE_APP_NAME="$app_name" \
        OXIDIZE_REDIS_HOST="$redis_host" \
        OXIDIZE_REDIS_PORT="$redis_port" \
        DATABASE_URL="$database_url" \
        cargo test -p oxidize-laravel --features "$features" --test e2e --quiet -- --ignored --nocapture)

    (cd "$shop" && env "${php_env[@]}" php artisan tinker --execute '
        $cache = Illuminate\Support\Facades\Cache::store("'"$store"'");
        $limiter = new Illuminate\Cache\RateLimiter($cache);
        if ($cache->get("e2e:from-rust") !== ["source" => "rust", "items" => [1, 2, 3], "price" => 0.1]) {
            fwrite(STDERR, "PHP read ".var_export($cache->get("e2e:from-rust"), true)."\n");
            exit(1);
        }
        if ($limiter->attempts(sha1("|203.0.113.7")) != 3) {
            fwrite(STDERR, "PHP counted ".$limiter->attempts(sha1("|203.0.113.7"))." hits\n");
            exit(1);
        }
        $lock = $cache->lock("e2e:lock-rust", 10);
        if ($lock->get()) {
            fwrite(STDERR, "PHP took the lock Rust holds\n");
            exit(1);
        }
        if ($cache->restoreLock("e2e:lock-rust", "not-the-owner")->release() || $lock->get()) {
            fwrite(STDERR, "PHP released the lock Rust holds without its owner\n");
            exit(1);
        }
        if (! $cache->restoreLock("e2e:lock-rust", "'"$(cat "$rust_lock_owner_file")"'")->release() || ! $lock->get()) {
            fwrite(STDERR, "PHP could not release Rust'"'"'s lock with its owner\n");
            exit(1);
        }
        $lock->release();
        echo "PHP read Rust'"'"'s value, counted its hits and respected its lock\n";')
done

# One laravel/ai conversation, answered in turns by both apps. The stand-in model answers from the
# search results in the history it's sent, so a right answer needs the other app's turn in it.
log "a conversation: PHP → Rust → PHP"
model_port=${E2E_MODEL_PORT:-8092}
PORT=$model_port FIRST_TOKEN_MS=0 TOKEN_DELAY_MS=0 node "$root/examples/fake-llm/server.mjs" >"$work/model.log" &
model_pid=$!
for _ in $(seq 1 50); do curl -s -o /dev/null "http://127.0.0.1:$model_port/health" && break; sleep 0.1; done
ask_php() {
    (cd "$shop" && env "${php_env[@]}" "OPENAI_COMPATIBLE_URL=http://127.0.0.1:$model_port/v1" php artisan tinker --execute '
        use App\Models\User;
        use Illuminate\Support\Facades\DB;
        $user = User::firstWhere("email", "assistant@example.com") ?? User::forceCreate(["name" => "Assistant", "email" => "assistant@example.com", "password" => bcrypt("password")]);
        DB::table("categories")->insertOrIgnore(["id" => 1, "name" => "Fasteners"]);
        foreach ([["Bolt 0001", 1137], ["Bolt 0002", 1100], ["Bolt 0003", 1300]] as [$name, $cents]) {
            DB::table("products")->insertOrIgnore(["category_id" => 1, "sku" => strtoupper(str_replace(" ", "-", $name)), "name" => $name, "net_cents" => $cents]);
        }
        $answer = (new App\Ai\Agents\ShopAssistant($user))->continueLastConversation($user)->stream("'"$1"'");
        foreach ($answer as $event);
        echo json_encode([
            "user" => $user->id,
            "answer" => $answer->text,
            "roles" => DB::table("agent_conversation_messages")->where("participant_id", $user->id)->orderBy("id")->pluck("role"),
            "conversations" => DB::table("agent_conversations")->where("participant_id", $user->id)->count(),
        ]);')
}
ask_php "Do you have bolts?" >"$work/conversation-php.json"
php_assert "$work/conversation-php.json" 'str_contains($json["answer"], "Bolt 0001 costs €11.37 net")' "PHP searched for bolts and answered"
(cd "$root" && env \
    E2E_MODE=conversation \
    E2E_USER_ID="$(php -r 'echo json_decode(file_get_contents($argv[1]), true)["user"];' "$work/conversation-php.json")" \
    OXIDIZE_AI_WRITES=true \
    AI_PROVIDER=ollama \
    OLLAMA_URL="http://127.0.0.1:$model_port/v1" \
    OLLAMA_MODEL=demo \
    OXIDIZE_SESSION_DRIVER=cookie \
    OXIDIZE_APP_KEY="$app_key" \
    OXIDIZE_APP_NAME="$app_name" \
    DATABASE_URL="$database_url" \
    cargo test -p oxidize-laravel --features "$features" --test e2e --quiet -- --ignored --nocapture)
ask_php "What would 200 of them cost?" >"$work/conversation-back.json"
php_assert "$work/conversation-back.json" 'str_contains($json["answer"], "200 pieces of Glove 0001, the cheapest of them, cost €500.00 net")' "PHP answered from the search Rust ran"
php_assert "$work/conversation-back.json" '$json["conversations"] === 1 && $json["roles"] === array_merge(...array_fill(0, 4, ["user", "assistant"]))' "one conversation holds all four turns, in order"

log "All drivers passed: ${drivers[*]}"
