#!/usr/bin/env bash
# GATE 2: `php artisan oxidize:install --no-interaction` on a fresh Laravel 13 app creates the
# Rust app in ./rust with the official installer, `cargo build` succeeds there, and both
# scaffolded routes answer: /oxidize/health, and /oxidize/whoami for a guest and for a user
# logged in on PHP. The Rust app gets the Oxidize agent skills next to the framework's, and
# its AGENTS.md describes Oxidize. Models imported from every table compile next to the new app's
# own User, and `cargo test` passes. Running the installer again changes nothing.
#
# The crate comes from this checkout (--crate-path) until the release is on crates.io.
#
#   scripts/gates/gate-2.sh
set -euo pipefail
source "$(dirname "$0")/lib.sh"

app="$gate_work/app"
fresh_app "$app"
cat > "$app/database/migrations/2026_01_01_000000_create_posts_table.php" <<'PHP'
<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public function up(): void
    {
        Schema::create('posts', function (Blueprint $table) {
            $table->id();
            $table->foreignId('user_id')->constrained();
            $table->string('title');
            $table->integer('views')->default(0);
            // inet and timetz on PostgreSQL...
            $table->ipAddress('author_ip')->nullable();
            $table->timeTz('publish_at')->nullable();
            $table->timestamps();
        });
    }
};
PHP
(cd "$app" && php artisan migrate --force --no-interaction --quiet)

log "Installing Oxidize"
(cd "$app" && php artisan oxidize:install --no-interaction --skip-build --crate-path="$root/crates/oxidize-laravel") \
    | tee "$gate_work/install.log"
[ -f "$app/rust/Cargo.toml" ] || fail "no Rust app in ./rust"
grep -q 'OxidizeServiceProvider' "$app/rust/src/app.rs" || fail "the provider isn't registered"
grep -q '"/oxidize/whoami"' "$app/rust/src/routes/web.rs" || fail "the routes aren't scaffolded"
grep -q 'oxidize:manifest --if-installed' "$app/composer.json" || fail "the composer hook is missing"
[ -f "$app/rust/oxidize.json" ] || fail "no manifest"
pass "installer created the Rust app, provider, routes, manifest and composer hook"

for skill in "$root"/resources/boost/skills/*/; do
    name=$(basename "$skill")
    cmp -s "$skill/SKILL.md" "$app/rust/.agents/skills/$name/SKILL.md" || fail "the $name skill wasn't copied to rust/.agents/skills"
done
[ -f "$app/rust/.agents/skills/writing-laravel-rust-apps/SKILL.md" ] || fail "the framework's own skills are gone"
grep -q '^## Oxidize for Laravel$' "$app/rust/AGENTS.md" || fail "rust/AGENTS.md doesn't describe Oxidize"
[ "$(grep -c '<!-- oxidize:start -->' "$app/rust/AGENTS.md")" = 1 ] || fail "rust/AGENTS.md has the Oxidize section more than once"
pass "the Rust app has the Oxidize agent skills and an Oxidize section in AGENTS.md"

log "cargo build in ./rust"
(cd "$app/rust" && cargo build --quiet) || fail "cargo build"
pass "cargo build succeeded"

log "Importing every table as a model, then cargo test"
(cd "$app" && php artisan oxidize:import --all) || fail "oxidize:import --all"
grep -q 'BelongsTo<super::user::User>' "$app/rust/src/models/post.rs" || fail "the post model has no relation to the app's User"
[ "$GATE_DB" != pgsql ] || grep -q 'pub author_ip: Option<IpAddr>' "$app/rust/src/models/post.rs" || fail "the post model can't read PostgreSQL's inet"
for file in "$app"/rust/src/models/*.rs; do
    module=$(basename "$file" .rs)
    [ "$module" = mod ] || grep -q "mod $module;" "$app/rust/src/models/mod.rs" || echo "pub mod $module;" >> "$app/rust/src/models/mod.rs"
done
(cd "$app/rust" && cargo test --quiet) || fail "cargo test in the new Rust app"
pass "imported models compile next to the app's User, and the app's tests pass"

log "Running the installer again"
before=$(cd "$app" && find rust/src rust/Cargo.toml rust/.env rust/AGENTS.md rust/.agents composer.json -type f -exec cksum {} + | sort)
(cd "$app" && php artisan oxidize:install --no-interaction --skip-build --crate-path="$root/crates/oxidize-laravel") \
    > "$gate_work/install-2.log"
after=$(cd "$app" && find rust/src rust/Cargo.toml rust/.env rust/AGENTS.md rust/.agents composer.json -type f -exec cksum {} + | sort)
[ "$before" = "$after" ] || { diff <(echo "$before") <(echo "$after") >&2; fail "the second run changed files"; }
grep -q 'Everything was already in place' "$gate_work/install-2.log" || fail "the second run reported changes: $(cat "$gate_work/install-2.log")"
pass "a second run changed nothing"

log "Starting both apps"
php_port=$(free_port)
rust_port=$(free_port)
start_php "$app" "$php_port" "$gate_work/php.log"
(cd "$app/rust" && exec env SERVER_PORT="$rust_port" cargo run --quiet) >"$gate_work/rust.log" 2>&1 &
gate_pids+=($!)
oxidize_minor=$(sed -n 's/^version = "\([0-9]*\.[0-9]*\)\..*/\1/p' "$root/crates/oxidize-laravel/Cargo.toml" | head -n 1)
wait_for_http "http://127.0.0.1:$rust_port/oxidize/health" 180 || { cat "$gate_work/rust.log" >&2; fail "Rust didn't start"; }

curl -sSf -o "$gate_work/health.json" "http://127.0.0.1:$rust_port/oxidize/health"
assert_json "$gate_work/health.json" '$json === ["status" => "ok", "runtime" => "rust", "oxidize" => $json["oxidize"]] && str_starts_with($json["oxidize"], "'"$oxidize_minor"'.")' "/oxidize/health"

curl -sSf -o "$gate_work/guest.json" "http://127.0.0.1:$rust_port/oxidize/whoami"
assert_json "$gate_work/guest.json" '$json === ["runtime" => "rust", "user" => null, "session" => "shared"]' "/oxidize/whoami for a guest"

# The browser keeps one cookie jar per host, and both apps run on 127.0.0.1...
curl -sSf -c "$gate_work/jar" -o "$gate_work/login.json" "http://127.0.0.1:$php_port/gate/login"
curl -sSf -b "$gate_work/jar" -o "$gate_work/user.json" "http://127.0.0.1:$rust_port/oxidize/whoami"
assert_json "$gate_work/user.json" '$json["user"] === ["id" => 1, "name" => "Gate Customer"]' "/oxidize/whoami for the user logged in on PHP"

log "GATE 2 passed"
