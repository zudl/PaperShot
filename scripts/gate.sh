#!/bin/bash
# Usage: scripts/gate.sh [client] [server]. Docs always run. Default: changes since the merge base with origin/master.
set -uo pipefail

# Test run time without compilation, s. Slower machines set their own; the defaults stay.
CLIENT_TEST_LIMIT="${CLIENT_TEST_LIMIT:-15}"
SERVER_TEST_LIMIT="${SERVER_TEST_LIMIT:-15}"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LOGS="$(mktemp -d)"
# A Homebrew cargo earlier in PATH ignores rust-toolchain.toml and has no Windows target.
export PATH="$HOME/.cargo/bin:$PATH"

within() { # <seconds> <limit>
    echo "test time: $1 s, limit $2 s"
    awk -v t="$1" -v l="$2" 'BEGIN { exit !(t <= l) }' || { echo "TEST TIME OVER LIMIT"; return 1; }
}

cargo_part() { # <directory> <test limit>
    cd "$ROOT/$1" &&
        cargo fmt --check &&
        cargo clippy --workspace --all-targets --locked -- -D warnings &&
        cargo test --workspace --locked --quiet --no-run || return 1
    local start=$SECONDS output status=0
    output="$(cargo test --workspace --locked --quiet 2>&1)" || status=$?
    printf '%s\n' "$output"
    [ "$status" -eq 0 ] || return 1
    grep -qE '^test result: ok\. [1-9][0-9]* passed' <<<"$output" || { echo "NO EXECUTED TESTS"; return 1; }
    local elapsed=$((SECONDS - start))
    within "$elapsed" "$2"
}

client_host() { cargo_part client "$CLIENT_TEST_LIMIT"; }
server() { cargo_part server "$SERVER_TEST_LIMIT"; }

# Own target dir: two cargo processes on one target dir block each other.
client_windows() {
    cd "$ROOT/client" &&
        cargo clippy -p papershot-core -p papershot-win --all-targets --locked \
            --target x86_64-pc-windows-msvc --target-dir target/windows-check -- -D warnings
}

client_linux() {
    docker info >/dev/null 2>&1 || { echo "SKIPPED: no Docker, the Linux app was not checked"; return 0; }
    "$ROOT/client/linux/l2/run.sh" test
}

docs() { "$ROOT/scripts/docs-check.sh"; }

changed_parts() {
    local base file client= server=
    base="$(git -C "$ROOT" merge-base HEAD origin/master 2>/dev/null)" || { echo client server; return; }
    if ! {
        git -C "$ROOT" diff --no-renames --name-only -z "$base" &&
        git -C "$ROOT" ls-files --others --exclude-standard -z
    } >"$LOGS/changed"; then
        echo client server
        return
    fi
    while IFS= read -r -d '' file; do
        case "$file" in
            scripts/gate.sh) client=client; server=server ;;
            client/*) client=client ;;
            server/*) server=server ;;
        esac
    done <"$LOGS/changed"
    echo "$client" "$server"
}

[ $# -gt 0 ] || set -- $(changed_parts)

checks=(docs)
for part in "$@"; do
    case "$part" in
        client)
            checks+=(client_host)
            [ "$(uname)" = Darwin ] && checks+=(client_windows client_linux)
            ;;
        server) checks+=("$part") ;;
        *) echo "unknown part: $part" >&2; exit 2 ;;
    esac
done

pids=()
for check in "${checks[@]}"; do
    (time "$check") >"$LOGS/$check.log" 2>&1 &
    pids+=($!)
done

failed=0
for i in "${!pids[@]}"; do
    log="$LOGS/${checks[$i]}.log"
    if wait "${pids[$i]}"; then
        echo "PASS ${checks[$i]} ($(awk '/^real/ {print $2}' "$log"))"
        grep -E 'docs: warning:|^SKIPPED:' "$log"
    else
        failed=1
        echo "FAIL ${checks[$i]} — $log"
        tail -40 "$log"
    fi
done
[ "$failed" = 1 ] || rm -rf "$LOGS"
exit $failed
