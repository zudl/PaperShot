#!/bin/bash
# Screen checks: run.sh [--scale 150] [--resume scenario] [core|full|scenario ...]; default: core.
# `soak`: recordings in a row with every core busy, L2_ROUNDS (30).
# L2_KEEP preserves the temporary home.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
client="$(cd "$here/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
scale=0 resume=
if [ "${1:-}" = --scale ]; then
    [ $# -ge 2 ] || { echo "missing percent after --scale" >&2; exit 2; }
    scale="$2"
    shift 2
fi
if [ "${1:-}" = --resume ]; then
    [ $# -ge 2 ] || { echo "missing scenario after --resume" >&2; exit 2; }
    resume="$2"
    shift 2
fi
case "${1:-core}" in
    core) [ $# -le 1 ] || exit 2; set -- capture-core drag-core record-core ;;
    full) [ $# -eq 1 ] || exit 2; set -- capture latency drag focus own editor record trim link connect library ;;
esac
if [ -n "$resume" ]; then
    while [ $# -gt 0 ] && [ "$1" != "$resume" ]; do shift; done
    [ $# -gt 0 ] || { echo "scenario $resume is outside this set" >&2; exit 2; }
fi

(cd "$client" && cargo build --release --locked --quiet -p papershot-win --bins --example l2) || exit 2

lock="${TEMP:-/tmp}/papershot-gui.lock"
home="$(mktemp -d)" && [ -d "$home" ] && windows_home="$(cygpath -wl "$home")" && [ -n "$windows_home" ] || exit 2
owned= child=
cleanup() {
    [ -z "$owned" ] || rm -rf "$lock"
    if [ -n "${L2_KEEP:-}" ]; then echo "home: $home"; else rm -rf "$home"; fi
}
trap cleanup EXIT
trap '[ -z "$child" ] || { kill "$child"; wait "$child"; }; exit 3' INT TERM HUP
until mkdir "$lock" 2>/dev/null; do
    old="$(sed -n 's/^l2 //p' "$lock/owner" 2>/dev/null)"
    if [ -n "$old" ] && ! kill -0 "$old" 2>/dev/null; then rm -rf "$lock"; else sleep 1; fi
done
owned=1
echo "l2 $$" >"$lock/owner"

"$client/target/release/examples/l2" "$client/target/release/papershot-win.exe" "$windows_home" "$scale" "$@" &
child=$!
wait "$child"
