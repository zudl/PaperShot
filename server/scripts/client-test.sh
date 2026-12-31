#!/bin/bash
# Uploads with the code of the client to a server of this checkout on port 9123.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --locked --quiet
data="$(mktemp -d)"
export PORT=9123 PAPERSHOT_BASE_URL=http://localhost:9123 PAPERSHOT_DATA="$data" PAPERSHOT_DEV_SIGN_IN=on PAPERSHOT_RESERVE_GB=0
target/debug/papershot-server &
server=$!
trap 'kill $server; wait $server; rm -r "$data"' EXIT
for _ in {1..50}; do target/debug/papershot-server health 2>/dev/null && break; sleep 0.1; done
sqlite3 "$data/papershot.db" "INSERT INTO account (id, public_id, created_at) VALUES (1, 'test', 0);
    INSERT INTO sign_in (id, account_id, issuer, sub, email, created_at, signed_in_at) VALUES (1, 1, 'test', 'test', 'test@localhost', 0, 0);
    INSERT INTO device (id, sign_in_id, name, token_sha256, created_at, last_used_at) VALUES (1, 1, 'Test', '$(printf token | shasum -a 256 | cut -d' ' -f1)', $(date +%s)000, $(date +%s)000);"
cd ../client
PAPERSHOT_TEST_SERVER=http://localhost:9123 PAPERSHOT_TEST_TOKEN=token \
    cargo test -p papershot-core --locked --quiet a_real_server -- --ignored
