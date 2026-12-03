#!/usr/bin/env bash
# Dalinar package smoke test (ticket 21). Needs curl and jq.
#
#   smoke.sh binary [PATH]   Before installing: run a built `dalinar` binary
#                            (default: ./pkg/dalinar/usr/bin/dalinar next to
#                            this script, i.e. makepkg's package dir) on a
#                            spare port with a throwaway data dir and check it
#                            serves the embedded UI, the bundled Engine
#                            Catalog and the Gateway, binds loopback only, and
#                            exits 0 on SIGTERM.
#   smoke.sh boot            After installing, enabling and rebooting: the
#                            user unit is enabled and active under lingering,
#                            started before anyone logged in, and every
#                            autostart Launch Profile is ready (since before
#                            the first login) and answers through the Gateway.
#   smoke.sh removed         After `pacman -R dalinar`: the service is gone
#                            and no Engine container was left running.
#
# DALINAR_URL (default http://127.0.0.1:8400) points `boot`/`removed` at the
# service, DALINAR_UNIT (default dalinar.service) at its user unit.
# Exit status: 0 if every check passed.

set -uo pipefail

URL="${DALINAR_URL:-http://127.0.0.1:${DALINAR_PORT:-8400}}"
UNIT="${DALINAR_UNIT:-dalinar.service}"
failures=0
pass() { printf '  ok    %s\n' "$*"; }
fail() { printf '  FAIL  %s\n' "$*"; failures=$((failures + 1)); }
info() { printf '        %s\n' "$*"; }
need() { command -v "$1" >/dev/null || { echo "smoke.sh: needs $1" >&2; exit 2; }; }
need curl
need jq

# `date -d` of a systemd/logind timestamp, in Unix seconds ("" if none).
epoch() { [[ -n $1 && $1 != n/a ]] && date -d "$1" +%s 2>/dev/null; }

# Earliest login of this user, in Unix seconds ("" if none). Only real
# logins count (Class=user*): with lingering, logind also lists the user
# manager itself as a session (Class=manager), started at boot.
first_login() {
    local id user earliest="" t class
    while read -r id _ user _; do
        [[ $user == "$USER" ]] || continue
        class="$(loginctl show-session "$id" -p Class --value 2>/dev/null)"
        [[ $class == user* ]] || continue
        t="$(epoch "$(loginctl show-session "$id" -p Timestamp --value 2>/dev/null)")"
        [[ -n $t ]] && { [[ -z $earliest || $t -lt $earliest ]] && earliest=$t; }
    done < <(loginctl list-sessions --no-legend 2>/dev/null)
    echo "$earliest"
}

# Unix seconds → "2026-11-25 07:03:38".
at() { date -d "@$1" '+%F %T'; }

smoke_binary() {
    local here bin port data cwd pid status
    here="$(cd "$(dirname "$0")" && pwd)"
    bin="${1:-$here/pkg/dalinar/usr/bin/dalinar}"
    echo "== binary: $bin"
    [[ -x $bin ]] || { fail "not an executable: $bin"; return; }
    bin="$(realpath "$bin")"

    "$bin" --help >/dev/null && pass "--help" || fail "--help"

    port="$(shuf -i 40000-59999 -n 1)"
    data="$(mktemp -d)"
    cwd="$(mktemp -d)" # an empty cwd: nothing may be read from the source tree
    (cd "$cwd" && exec "$bin" --port "$port" --data-dir "$data") >"$data/log" 2>&1 &
    pid=$!
    local base="http://127.0.0.1:$port"
    for _ in $(seq 100); do curl -fsS "$base/api/service" >/dev/null 2>&1 && break; sleep 0.1; done

    curl -fsS "$base/api/service" | jq -e '.version and .gateway_url' >/dev/null \
        && pass "control API: $(curl -fsS "$base/api/service" | jq -c .)" || fail "control API /api/service"
    curl -fsS "$base/" | grep -qi '<html' && pass "web UI served (embedded)" || fail "web UI at /"
    curl -fsS "$base/js/app.js" >/dev/null && pass "UI scripts embedded" || fail "UI scripts at /js/app.js"
    local engines
    engines="$(curl -fsS "$base/api/engines" | jq -r '[.engines[].id] | join(", ")')"
    [[ -n $engines ]] && pass "bundled Engine Catalog: $engines" || fail "no bundled Engines"
    curl -fsS "$base/v1/models" | jq -e '.data | type == "array"' >/dev/null \
        && pass "Gateway /v1/models" || fail "Gateway /v1/models"
    curl -fsS "$base/api/host" | jq -e '.devices | type == "array"' >/dev/null \
        && pass "Device Probe: $(curl -fsS "$base/api/host" | jq -r '[.devices[].name] | join(", ")')" \
        || fail "Device Probe /api/host"
    if ss -ltn "sport = :$port" | tail -n +2 | awk '{print $4}' | grep -qv '^127\.0\.0\.1:'; then
        fail "listens on a non-loopback address"
    else
        pass "listens on 127.0.0.1 only"
    fi

    kill -TERM "$pid"
    for _ in $(seq 100); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
    if kill -0 "$pid" 2>/dev/null; then
        fail "still running 10 s after SIGTERM"; kill -KILL "$pid"
    else
        wait "$pid"; status=$?
        [[ $status -eq 0 ]] && pass "exits 0 on SIGTERM" || fail "exit status $status on SIGTERM"
    fi
    rm -rf "$data" "$cwd"
}

smoke_boot() {
    echo "== boot: $URL (user $USER)"
    [[ "$(loginctl show-user "$USER" -p Linger --value 2>/dev/null)" == yes ]] \
        && pass "lingering is on" || fail "lingering is off: loginctl enable-linger"
    [[ "$(systemctl --user is-enabled "$UNIT" 2>/dev/null)" == enabled ]] \
        && pass "$UNIT is enabled" || fail "$UNIT not enabled: systemctl --user enable --now $UNIT"
    [[ "$(systemctl --user is-active "$UNIT" 2>/dev/null)" == active ]] \
        && pass "$UNIT is active" || fail "$UNIT not active (journalctl --user -u $UNIT)"
    [[ "$(systemctl --user show "$UNIT" -p FragmentPath --value)" == /usr/lib/systemd/user/dalinar.service ]] \
        && pass "the packaged unit (/usr/lib/systemd/user)" || fail "unit is not the packaged one"

    local boot started login
    boot="$(epoch "$(uptime -s)")"
    started="$(epoch "$(systemctl --user show "$UNIT" -p ActiveEnterTimestamp --value)")"
    login="$(first_login)"
    info "boot $(at "$boot"), service started $(at "${started:-0}")"
    if [[ -n $login ]]; then info "first login of $USER: $(at "$login")"; else info "no login of $USER yet"; fi
    if [[ -z $login ]]; then
        pass "started with no one logged in (no session for $USER)"
    elif [[ -n $started && $started -le $login ]]; then
        pass "started $((login - started)) s before the first login"
    else
        fail "started after the first login: reboot again and don't log in at the Host for a few minutes"
    fi

    local profiles instances models
    profiles="$(curl -fsS "$URL/api/launch-profiles")" || { fail "control API unreachable at $URL"; return; }
    instances="$(curl -fsS "$URL/api/instances")"
    models="$(curl -fsS "$URL/v1/models")"
    local n=0 id name inst state ready reply
    while IFS=$'\t' read -r id name; do
        [[ -n $id ]] || continue
        n=$((n + 1))
        echo "-- autostart Profile \`$name\` ($id)"
        inst="$(jq -c --arg id "$id" '[.instances[] | select(.launch_profile_id == $id)] | last' <<<"$instances")"
        state="$(jq -r '.state // "none"' <<<"$inst")"
        [[ $state == ready ]] && pass "Instance $(jq -r .id <<<"$inst") is ready" \
            || fail "Instance state: $state $(jq -c '.error // empty' <<<"$inst")"
        ready="$(jq -r '.ready_at // empty' <<<"$inst")"
        if [[ -n $ready ]]; then
            info "ready at $(at "$ready"), $((ready - boot)) s after boot, $(jq -r .restarts <<<"$inst") restarts"
            if [[ -z $login || $ready -le $login ]]; then
                pass "ready before anyone logged in"
            else
                fail "ready only after the first login (or restarted since)"
            fi
        fi
        jq -e --arg n "$name" 'any(.data[]; .id == $n)' <<<"$models" >/dev/null \
            && pass "listed by the Gateway (/v1/models)" || fail "not in /v1/models"
        reply="$(curl -sS -m 300 -w '\n%{http_code}' "$URL/v1/chat/completions" \
            -H 'content-type: application/json' \
            -d "$(jq -nc --arg m "$name" '{model: $m, max_tokens: 8, messages: [{role: "user", content: "Say hi."}]}')")"
        if [[ "$(tail -n1 <<<"$reply")" == 200 ]] && sed '$d' <<<"$reply" | jq -e '.choices | length > 0' >/dev/null 2>&1; then
            pass "answers through the Gateway: $(sed '$d' <<<"$reply" | jq -c '.choices[0].message.content // .choices[0].text' | cut -c1-60)"
        else
            fail "Gateway chat completion: $(tr '\n' ' ' <<<"$reply" | cut -c1-200)"
        fi
    done < <(jq -r '.profiles[] | select(.autostart) | [.id, .name] | @tsv' <<<"$profiles")
    [[ $n -gt 0 ]] && info "$n autostart Profile(s)" || fail "no autostart Launch Profile: mark one in the UI, then reboot"
}

smoke_removed() {
    echo "== removed"
    [[ ! -e /usr/bin/dalinar ]] && pass "/usr/bin/dalinar is gone" || fail "/usr/bin/dalinar still installed"
    [[ "$(systemctl --user is-active "$UNIT" 2>/dev/null)" != active ]] \
        && pass "$UNIT is not running" || fail "$UNIT still active"
    curl -fsS -m 2 "$URL/api/service" >/dev/null 2>&1 \
        && fail "something still serves $URL" || pass "nothing serves $URL"
    local left
    left="$(podman ps --filter label=dalinar.instance --format '{{.Names}}' 2>/dev/null)"
    [[ -z $left ]] && pass "no Engine container left running" || fail "containers left running: $left"
}

case "${1:-}" in
binary) smoke_binary "${2:-}" ;;
boot) smoke_boot ;;
removed) smoke_removed ;;
*) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac

if [[ $failures -eq 0 ]]; then echo "PASS"; else echo "FAIL ($failures)"; exit 1; fi
