#!/usr/bin/env bash
# GATE 3: `php artisan oxidize:dev` and front-door mode on a fresh Laravel 13 app.
#
# After `oxidize:install`, `oxidize:dev` starts `php artisan serve` and `laravel dev` and prints
# one URL. One cookie jar (a browser session) talks only to that URL: it logs in through a PHP
# route, /oxidize/whoami in Rust shows the user, PHP pages still work, and a logout in PHP shows
# up in Rust. Ctrl+C (SIGINT) stops both apps.
#
#   scripts/gates/gate-3.sh
set -euo pipefail
source "$(dirname "$0")/lib.sh"

app="$gate_work/app"
fresh_app "$app"
(cd "$app" && php artisan migrate --force --no-interaction --quiet)
(cd "$app" && php artisan oxidize:install --no-interaction --crate-path="$root/crates/oxidize-laravel") \
    > "$gate_work/install.log" 2>&1 || { cat "$gate_work/install.log" >&2; fail "oxidize:install"; }
grep -q '\.fallback(' "$app/rust/src/routes/web.rs" && fail "the app's 404 fallback is still there"
pass "installed, with the app's 404 fallback replaced by the front door"

log "Starting php artisan oxidize:dev"
port=$(free_port)
(cd "$app" && exec php artisan oxidize:dev --no-herd --port="$port") > "$gate_work/dev.log" 2>&1 &
dev_pid=$!
gate_pids+=($dev_pid)
url="http://127.0.0.1:$port"
for _ in $(seq 1 600); do
    grep -q "Open $url" "$gate_work/dev.log" && break
    kill -0 "$dev_pid" 2>/dev/null || { cat "$gate_work/dev.log" >&2; fail "oxidize:dev exited"; }
    sleep 0.5
done
grep -q "Open $url" "$gate_work/dev.log" || { cat "$gate_work/dev.log" >&2; fail "oxidize:dev never printed its URL"; }
pass "oxidize:dev printed one URL: $url"
grep -q '^\[php\]' "$gate_work/dev.log" || fail "no [php] log lines"
grep -q '^\[rust\]' "$gate_work/dev.log" || fail "no [rust] log lines"
pass "logs are prefixed with [php] and [rust]"

jar="$gate_work/browser.jar"
get() { curl -sS -b "$jar" -c "$jar" -o "$gate_work/$2" -w '%{http_code}' "$url$1"; }

[ "$(get /oxidize/whoami guest.json)" = 200 ] || fail "whoami as a guest"
assert_json "$gate_work/guest.json" '$json["user"] === null && $json["runtime"] === "rust"' "Rust sees a guest before login"

[ "$(get /gate/login login.json)" = 200 ] || fail "login through the front door"
assert_json "$gate_work/login.json" '$json["name"] === "Gate Customer"' "logged in through a PHP route on the one URL"

[ "$(get /oxidize/whoami user.json)" = 200 ] || fail "whoami after login"
assert_json "$gate_work/user.json" '$json["user"]["name"] === "Gate Customer" && $json["runtime"] === "rust"' "/oxidize/whoami in Rust shows the PHP user"

[ "$(get /gate/php-page php.json)" = 200 ] || fail "a PHP page"
assert_json "$gate_work/php.json" '$json["runtime"] === "php" && $json["user"]["name"] === "Gate Customer"' "a PHP page still works, with the same session"

# Laravel Rust 0.3 fallbacks answer only GET and HEAD; forms must still reach PHP, with its
# CSRF check and method spoofing.
token=$(php -r 'echo json_decode(file_get_contents($argv[1]), true)["csrf_token"];' "$gate_work/login.json")
post() { curl -sS -b "$jar" -c "$jar" -o "$gate_work/$2" -w '%{http_code}' --data-urlencode "_token=$token" "${@:3}" "$url$1"; }
[ "$(post /gate/form form.json --data-urlencode 'title=Hello')" = 200 ] || fail "a form POST through the front door"
assert_json "$gate_work/form.json" '$json["runtime"] === "php" && $json["method"] === "POST" && $json["title"] === "Hello"' "a form POST reaches PHP through the front door"
[ "$(post /gate/form spoofed.json --data-urlencode '_method=PUT' --data-urlencode 'title=Hello')" = 200 ] || fail "a spoofed PUT through the front door"
assert_json "$gate_work/spoofed.json" '$json["method"] === "PUT"' "PHP sees the spoofed PUT"
head -c 1500000 /dev/urandom > "$gate_work/photo.bin"
[ "$(curl -sS -b "$jar" -c "$jar" -o "$gate_work/upload.json" -w '%{http_code}' -F _method=PUT -F "_token=$token" -F title=Hello -F "photo=@$gate_work/photo.bin" "$url/gate/upload")" = 200 ] || fail "an upload through the front door"
assert_json "$gate_work/upload.json" '$json === ["title" => "Hello", "name" => "photo.bin", "sha1" => "'"$(php -r 'echo sha1_file($argv[1]);' "$gate_work/photo.bin")"'"]' "PHP gets an uploaded file whole"
[ "$(curl -sS -b "$jar" -o /dev/null -w '%{http_code}' -H 'Accept: application/json' --data 'title=x' "$url/gate/form")" = 419 ] || fail "a POST without a token should get PHP's 419"
pass "PHP's CSRF check still applies"

[ "$(get / welcome.html)" = 200 ] && grep -qi 'laravel' "$gate_work/welcome.html" || fail "the PHP welcome page"
pass "the PHP welcome page renders through the front door"
[ "$(get /no-such-page missing.html)" = 404 ] || fail "an unknown page should be PHP's 404"
pass "unknown pages get PHP's 404"

[ "$(get /gate/logout logout.json)" = 200 ] || fail "logout"
[ "$(get /oxidize/whoami after.json)" = 200 ] || fail "whoami after logout"
assert_json "$gate_work/after.json" '$json["user"] === null' "the PHP logout shows up in Rust"

log "Stopping with Ctrl+C"
kill -INT "$dev_pid"
for _ in $(seq 1 40); do kill -0 "$dev_pid" 2>/dev/null || break; sleep 0.5; done
kill -0 "$dev_pid" 2>/dev/null && fail "oxidize:dev is still running after SIGINT"
sleep 1
curl -s -o /dev/null "$url/oxidize/health" && fail "the Rust app still answers after Ctrl+C"
pass "Ctrl+C stopped oxidize:dev and both apps"

log "GATE 3 passed"
