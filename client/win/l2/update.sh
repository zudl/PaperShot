#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
export PATH="$HOME/.cargo/bin:$PATH"
server=https://shots.example.com
program="$PWD/target/debug/examples/update.exe" preset="$PWD/target/debug/examples/preset.exe"
BRAND_SERVER="$server" cargo build --quiet --locked -p papershot-win --example update
cp "$program" "$preset"
cargo build --quiet --locked -p papershot-win --example update
version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)"

# In the folder of the user, not in the temporary one: elsewhere nothing is replaced.
profile="$(cygpath -u "$USERPROFILE")"
work="$(mktemp -d "$profile/update-check.XXXXXX")" outside=
trap 'rm -rf "${work:?}" ${outside:+"$outside"}' EXIT
as() { # <major> <minor> <patch> <file> [program]: with this number in its resources
    V="$(printf '%02x00%02x000000%02x00' "$2" "$1" "$3")" perl -0777 -pe \
        'BEGIN { binmode STDIN; binmode STDOUT; $v = pack "H*", $ENV{V} } s/(\xbd\x04\xef\xfe\x00\x00\x01\x00).{8}/$1$v/s' <"${5:-$program}" >"$4"
    chmod +x "$4"
}
failed=0
check() { # <what> <expected> <got>
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: $3"; failed=1; fi
}
place="$work/Programs" folder="$work/data"
fresh() { # <major> <minor> <patch> [program]
    unpacked() { :; }
    started() { :; }
    rm -rf "$place" "$folder"
    mkdir "$place" "$folder"
    as "$1" "$2" "$3" "$place/Check.exe" "${4:-}"
}
reached() { # <step>
    for _ in {1..100}; do ! grep -qsE "^($1|ended)" "$work/said" || return 0; sleep 0.1; done
    echo "not $1 in 10 s" >&2
    exit 1
}
# The old process, step by step. What a case does meanwhile: `unpacked` after the check, `started` when the new copy waits.
update() {
    rm -f "$work/said"
    { reached unpacked; unpacked; echo; reached waits; started; echo; } |
        { "$place/Check.exe" --update "$(cygpath -w "$program")" "$version" "$(cygpath -w "$folder")" || echo ended; } |
        tee "$work/said" | sed -E 's/\r$//; /^(unpacked|waits|ended)$/d'
}
said() { # <lines>
    for _ in {1..75}; do [ "$(cat "$place/started.txt" 2>/dev/null | wc -l)" -ge "$1" ] && break; sleep 0.2; done
    tr -d '\r' <"$place/started.txt" | paste -sd, | sed 's/ *,/,/g; s/ *$//'
}
same() { cmp -s "$1" "$2" && echo same || echo other; }
as 0 0 9 "$work/old.exe"

# One attempt each: a program that has just ended must not hold its file any more.
for round in {1..5}; do
    fresh 0 0 9
    started() { [ "$(same "$place/Check.exe" "$work/old.exe")" = same ] || touch "$work/early"; }
    update
    check "$round: replaced after the old one has ended, then started" "0.0.9 ends,$version starts" "$(said 2)"
done
check 'nothing happens while the old one runs' no "$([ -e "$work/early" ] && echo yes || echo no)"
check 'the new one is in its place' same "$(same "$place/Check.exe" "$program")"
check 'the old one is kept in the data folder' same "$(same "$folder/new/previous.exe" "$work/old.exe")"

fresh 0 0 9 "$preset"
"$place/Check.exe"
update
check 'the neutral build replaces a preset and keeps its server' \
    "0.0.9 starts with $server,0.0.9 ends,$version starts with $server" "$(said 3)"
cmp -s "$program" "$preset" && check 'the preset is another program' other same

fresh 0 0 9
# A running program can be moved away, not written over.
started() { mv "$place/Check.exe" "$work/moved.exe"; as 9 9 9 "$place/Check.exe"; }
update
check 'a newer one put there meanwhile is only started' '0.0.9 ends,9.9.9 starts' "$(said 2)"
fresh 0 0 9
started() { mv "$place/Check.exe" "$work/moved.exe"; as 0 0 8 "$place/Check.exe"; }
update
check 'any other one too' '0.0.9 ends,0.0.8 starts' "$(said 2)"

fresh 0 0 9
unpacked() { rm -f "$folder"/new/*.exe; as 9 9 9 "$folder/new/$(sed -n 's/^BRAND_NAME=//p' brand/neutral.env).exe"; }
check 'another copy in the data folder' 'The update failed signature verification.' "$(update)"
check 'nothing is changed then' same "$(same "$place/Check.exe" "$work/old.exe")"

if [[ "$PWD" != "$profile"/* ]]; then
    outside="$(mktemp -d "$PWD/target/update-check.XXXXXX")"
    place="$outside/Programs"
    fresh 0 0 9
    check 'an application outside the folder of the user' refused "$(update)"
    check 'nothing is changed then either' same "$(same "$place/Check.exe" "$work/old.exe")"
fi
exit "$failed"
