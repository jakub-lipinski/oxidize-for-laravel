#!/usr/bin/env bash
# GATE 6: installing in the order the README gives (composer require, then oxidize:install,
# with no migrate in between), then `php artisan oxidize:deploy` for production.
#
# The installer creates the Oxidize tables with --migrate and runs only that migration. The
# deploy step mirrors APP_ENV and APP_DEBUG into rust/.env, builds the release binary and writes
# Supervisor and systemd configs. The gate runs the Supervisor config with a supervisord of its
# own: the server answers, comes back after a kill, and the worker drains a message PHP sends
# with Oxidize::toRust(). With passwordless sudo and systemd (CI on Linux), it also starts the
# systemd units and checks the server and the worker the same way.
#
# Needs python3 for Supervisor.
#
#   scripts/gates/gate-6.sh
set -euo pipefail
source "$(dirname "$0")/lib.sh"

app="$gate_work/app"
fresh_app "$app"

log "Installing Oxidize without migrating first"
(cd "$app" && php artisan oxidize:install --no-interaction --migrate --skip-build --crate-path="$root/crates/oxidize-laravel") \
    > "$gate_work/install.log" 2>&1 || { cat "$gate_work/install.log" >&2; fail "oxidize:install"; }
(cd "$app" && php artisan migrate:status) > "$gate_work/migrate-status.log"
grep -q 'create_oxidize_tables .* Ran' "$gate_work/migrate-status.log" \
    || { cat "$gate_work/migrate-status.log" >&2; fail "the Oxidize tables weren't created"; }
pass "oxidize:install --migrate created the Oxidize tables"

rust_port=$(free_port)
set_env "$app/rust/.env" SERVER_PORT "$rust_port"
set_env "$app/.env" APP_ENV production
set_env "$app/.env" APP_DEBUG false

log "Running oxidize:deploy (release build)"
(cd "$app" && php artisan oxidize:deploy --name=gate-rust) > "$gate_work/deploy.log" 2>&1 \
    || { cat "$gate_work/deploy.log" >&2; fail "oxidize:deploy"; }
[ "$(env_value "$app/rust/.env" APP_ENV)" = production ] || fail "rust/.env kept APP_ENV=$(env_value "$app/rust/.env" APP_ENV)"
[ "$(env_value "$app/rust/.env" APP_DEBUG)" = false ] || fail "rust/.env kept APP_DEBUG=$(env_value "$app/rust/.env" APP_DEBUG)"
for file in supervisor.conf gate-rust.service gate-rust-worker.service; do
    [ -f "$app/rust/deploy/$file" ] || fail "no rust/deploy/$file"
done
pass "oxidize:deploy matched the environment and wrote the Supervisor and systemd configs"

# Sends a message PHP to Rust that no Rust job handles: the worker takes it off oxidize_messages
# and records it in oxidize_failed_jobs.
send_and_drain() {
    local label=$1 i
    (cd "$app" && php artisan tinker --execute 'Oxidize\Facades\Oxidize::toRust("gate.deploy", []);') >/dev/null
    for ((i = 0; i < 120; i++)); do
        left=$(cd "$app" && php artisan tinker --execute 'echo DB::table("oxidize_messages")->count();')
        [ "$left" = 0 ] && { pass "$label: the worker took the message from PHP"; return 0; }
        sleep 0.5
    done
    fail "$label: the message stayed in oxidize_messages"
}

log "Running the Supervisor config"
python3 -m venv "$gate_work/venv" && "$gate_work/venv/bin/pip" install --quiet --disable-pip-version-check supervisor || fail "pip install supervisor"
cat > "$gate_work/supervisord.conf" <<INI
[supervisord]
logfile=$gate_work/supervisord.log
pidfile=$gate_work/supervisord.pid
nodaemon=true

[unix_http_server]
file=$gate_work/supervisor.sock

[rpcinterface:supervisor]
supervisor.rpcinterface_factory = supervisor.rpcinterface:make_main_rpcinterface

[supervisorctl]
serverurl=unix://$gate_work/supervisor.sock

[include]
files = $app/rust/deploy/supervisor.conf
INI
"$gate_work/venv/bin/supervisord" -c "$gate_work/supervisord.conf" &
gate_pids+=($!)
ctl() { "$gate_work/venv/bin/supervisorctl" -c "$gate_work/supervisord.conf" "$@"; }

wait_for_http "http://127.0.0.1:$rust_port/oxidize/health" 60 \
    || { cat "$gate_work/supervisord.log" "$app/rust/storage/logs/gate-rust.log" >&2; fail "the Rust server didn't start under Supervisor"; }
# Supervisor reports STARTING for the first second (startsecs)...
for ((i = 0; i < 40; i++)); do
    [[ "$(ctl status gate-rust-worker)" == *RUNNING* ]] && break
    sleep 0.25
done
[[ "$(ctl status gate-rust-worker)" == *RUNNING* ]] || { ctl status >&2; fail "the worker isn't running"; }
pass "Supervisor runs the server and the worker"

kill -9 "$(ctl pid gate-rust)"
sleep 1
wait_for_http "http://127.0.0.1:$rust_port/oxidize/health" 30 || fail "Supervisor didn't restart the server"
pass "Supervisor restarted the server after a kill"

send_and_drain "Supervisor"
ctl shutdown >/dev/null

if command -v systemctl >/dev/null && [ -d /run/systemd/system ] && sudo -n true 2>/dev/null; then
    log "Running the systemd units"
    sudo cp "$app/rust/deploy/"*.service /etc/systemd/system/
    sudo systemctl daemon-reload
    sudo systemctl start gate-rust gate-rust-worker
    wait_for_http "http://127.0.0.1:$rust_port/oxidize/health" 60 \
        || { sudo journalctl -u gate-rust --no-pager | tail -30 >&2; fail "the Rust server didn't start under systemd"; }
    pass "systemd runs the server"
    send_and_drain "systemd"
    sudo systemctl stop gate-rust gate-rust-worker
    sudo rm /etc/systemd/system/gate-rust.service /etc/systemd/system/gate-rust-worker.service
    sudo systemctl daemon-reload
else
    log "Skipped the systemd units: they need systemd and passwordless sudo"
fi

pass "GATE 6"
