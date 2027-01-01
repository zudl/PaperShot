#!/bin/bash
# Screen checks: run.sh [--build] [--resume scenario] [core|full|scenario ...]; default: core.
# --build replaces the main checkout’s bundle. macOS remembers capture approval per path.
# `deletion` starts a server of its own, and leaves captures of the pattern in the Trash.
# L2_PICTURES: a folder for pictures of our windows.
# L2_KNOWN_WINDOWS: ids of system windows that may stay open. L2_KEEP: keeps the home of the run.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
client="$(cd "$here/../.." && pwd)"
main="$(cd "$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"
release="$main/client/target/release"
. "$client/scripts/brand.sh"
app="$release/$BRAND_NAME.app"
if [ -d "$app" ]; then
    there="$(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist")"
    [ "$there" = "$BRAND_ID" ] || { echo "$app is ${there:-unreadable}, not $BRAND_ID: set BRANDING" >&2; exit 2; }
fi
lock=/tmp/papershot-gui.lock
build= resume=
[ "${1:-}" != --build ] || { build=1; shift; }
if [ "${1:-}" = --resume ]; then
    [ $# -ge 2 ] || { echo "missing scenario after --resume" >&2; exit 2; }
    resume="$2"
    shift 2
fi
case "${1:-core}" in
    core) [ $# -le 1 ] || exit 2; set -- capture-core window-core drag-core record-core ;;
    full) [ $# -eq 1 ] || exit 2; set -- capture latency drag editor switching crop zoom annotate window record seen folders trim discard close library orders refused deletion ;;
esac
if [ -n "$resume" ]; then
    while [ $# -gt 0 ] && [ "$1" != "$resume" ]; do shift; done
    [ $# -gt 0 ] || { echo "scenario $resume is outside this set" >&2; exit 2; }
fi

driver="$client/target/l2"
mkdir -p "$client/target"
[ "$driver" -nt "$here/l2.swift" ] || swiftc -O "$here/l2.swift" -o "$driver" || exit 2

running() { pgrep -f "^$app/Contents/MacOS/"; }
home="$(mktemp -d /tmp/papershot-l2.XXXXXX)"
owned= awake= child= started= server=
cleanup() {
    [ -z "$awake" ] || kill "$awake" 2>/dev/null
    [ -z "$server" ] || kill "$server" 2>/dev/null
    # Only after a crash of the driver: else it has ended the app.
    if [ -n "$started" ] && left="$(running)"; then
        sleep 4
        kill $left
        while running >/dev/null; do sleep 0.2; done
    fi
    [ -z "$owned" ] || rm -rf "$lock"
    if [ -n "${L2_KEEP:-}" ]; then echo "home: $home"; else rm -rf "$home"; fi
}
trap cleanup EXIT
trap '[ -z "$child" ] || { kill "$child"; wait "$child"; }; exit 3' INT TERM HUP

data="$home/Library/Application Support/$BRAND_FOLDER"
mkdir -p "$data"
# The driver answers Save As… with these.
mkdir -p "$home/Saved/Pictures" "$home/Saved/Videos"
cat >"$data/settings.json" <<JSON
{"checkUpdates": false, "keys": {
  "capture.area.copy": ["Control+Alt+Meta+Digit5"], "editor.openLatest": ["Control+Alt+Meta+Digit3"],
  "capture.area.annotate": ["Control+Alt+Meta+Digit6"], "capture.screen.copy": ["Control+Alt+Meta+Digit7"],
  "record.toggle": ["Control+Alt+Meta+Digit4"],
  "capture.area.link": [], "library.open": ["Control+Alt+Meta+Digit8"]}}
JSON

serve() {
    local program="$client/../server/target/debug/papershot-server" port=19023 stamp token key
    (cd "$client/../server" && cargo build --quiet --locked) || return 1
    ! nc -z 127.0.0.1 $port || { echo "port $port is taken" >&2; return 1; }
    mkdir "$home/server"
    export L2_SERVER="http://127.0.0.1:$port"
    PORT=$port PAPERSHOT_BASE_URL="$L2_SERVER" PAPERSHOT_DATA="$home/server" PAPERSHOT_DEV_SIGN_IN=on \
        "$program" >"$home/server.log" 2>&1 &
    server=$!
    for _ in {1..50}; do ! curl -sfm 1 "$L2_SERVER/health" >/dev/null || break; sleep 0.1; done
    stamp="$(date +%s)000" token="$(openssl rand -hex 16)"
    sqlite3 "$home/server/papershot.db" "
        INSERT INTO account (public_id, created_at) VALUES ('l2', $stamp);
        INSERT INTO sign_in (account_id, issuer, sub, email, created_at, signed_in_at)
        SELECT id, 'l2', 'l2', 'l2@example.test', $stamp, $stamp FROM account;
        INSERT INTO device (sign_in_id, name, token_sha256, created_at, last_used_at)
        SELECT id, 'l2', '$(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)', $stamp, $stamp FROM sign_in;" || return 1
    key="$(curl -sfm 2 "$L2_SERVER/api/server" | plutil -extract key raw -)" || return 1
    (umask 077; printf '{"%s": {"token": "%s", "accountId": "l2", "email": "l2@example.test"}}' "$key" "$token" >"$data/sign-in.json")
    curl -sfm 2 -H "Authorization: Bearer $token" "$L2_SERVER/api/1/media" >/dev/null
}
case " $* " in *" deletion "*) serve || { echo "no server" >&2; exit 2; } ;; esac

caffeinate -d &
awake=$!
idle() { ioreg -r -d 1 -c IOHIDSystem | awk '/"HIDIdleTime"/ {print int($NF / 1e9); exit}'; }
take() { mkdir "$lock" 2>/dev/null && owned=1 && echo "l2 $$" >"$lock/owner"; }

dirty="$(git -C "$here" status --porcelain -- "$client")"
[ -n "$build" ] || [ -z "$dirty" ] || { echo "uncommitted changes in $client: run with --build" >&2; exit 2; }
commit="$(git -C "$here" rev-parse HEAD)${dirty:+-dirty}"
if [ -n "$build" ] && [ "$client/target/release" != "$release" ]; then
    "$client/mac/scripts/bundle.sh" || exit 2
fi
until [ "$(idle)" -ge 10 ] && take; do sleep 1; done
! running >/dev/null || { echo "it runs already from $app"; exit 3; }
if [ -n "$build" ]; then
    if [ "$client/target/release" = "$release" ]; then
        "$client/mac/scripts/bundle.sh" || exit 2
    else
        mkdir -p "$release"
        rm -rf "${app:?}" "${release:?}/$BRAND_NAME.commit"
        mv "$client/target/release/$BRAND_NAME.app" "$client/target/release/$BRAND_NAME.commit" "$release/" || exit 2
    fi
fi
codesign --verify --strict "$app" || exit 2
built="$(cat "$release/$BRAND_NAME.commit" 2>/dev/null)"
echo "bundle of ${built:-an unknown commit}"
[ "$built" = "$commit" ] || { echo "asked for $commit: run with --build"; exit 2; }

started=1
"$driver" "$app" "$home" "$BRAND_FOLDER" "$@" &
child=$!
wait "$child"
