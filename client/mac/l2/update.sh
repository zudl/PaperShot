#!/bin/bash
# Certificates in a keychain file of its own; the login keychain and the search list are not touched.
set -euo pipefail
cd "$(dirname "$0")/../.."
export PATH="$HOME/.cargo/bin:$PATH"
server=https://shots.example.com
program="$PWD/target/debug/examples/update" preset="$PWD/target/debug/examples/preset"
BRAND_SERVER="$server" cargo build --quiet --locked -p papershot-mac --example update
cp "$program" "$preset"
cargo build --quiet --locked -p papershot-mac --example update
version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)"

# On the disk of the home, not under the temporary folder: elsewhere nothing is replaced.
work="$(mktemp -d "$HOME/Library/Caches/update-check.XXXXXX")"
keychain="$work/check.keychain-db"
trap 'security delete-keychain "$keychain" 2>/dev/null; rm -rf "${work:?}"' EXIT
security create-keychain -p check "$keychain"
for name in first second; do
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -keyout "$work/key" -out "$work/$name.pem" -days 2 -subj "/CN=Invented $name" \
        -addext keyUsage=critical,digitalSignature -addext extendedKeyUsage=critical,codeSigning 2>/dev/null
    /usr/bin/openssl pkcs12 -export -inkey "$work/key" -in "$work/$name.pem" -out "$work/$name.p12" -passout pass:check
    security import "$work/$name.p12" -k "$keychain" -P check -T /usr/bin/codesign >/dev/null
done
security set-key-partition-list -S apple-tool:,apple: -s -k check "$keychain" >/dev/null

app() { # <version> <certificate, or - for none> <folder> [program]
    local app="$3/Update Check.app" hash=- options=()
    mkdir -p "$app/Contents/MacOS"
    cp "${4:-$program}" "$app/Contents/MacOS/check"
    plutil -create xml1 "$app/Contents/Info.plist"
    for pair in CFBundleIdentifier=test.papershot.update-check CFBundleExecutable=check CFBundlePackageType=APPL \
        "CFBundleShortVersionString=$1"; do
        plutil -insert "${pair%%=*}" -string "${pair#*=}" "$app/Contents/Info.plist"
    done
    plutil -insert LSBackgroundOnly -bool true "$app/Contents/Info.plist"
    if [ "$2" != - ]; then
        hash="$(/usr/bin/openssl x509 -in "$work/$2.pem" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g')"
        options=(--keychain "$keychain" --requirements "=designated => identifier \"test.papershot.update-check\" and certificate leaf = H\"$hash\"")
    fi
    codesign --force --sign "$hash" --timestamp=none ${options[@]+"${options[@]}"} "$app" 2>/dev/null
}
archive() { # <version> <certificate>
    rm -rf "$work/new"
    app "$1" "$2" "$work/new/folder"
    ditto -c -k --keepParent "$work/new/folder" "$work/$2.zip"
}
failed=0
check() { # <what> <expected> <got>
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: $3"; failed=1; fi
}
place="$work/Applications" folder="$work/data"
fresh() { # <version> <certificate> [program]
    unpacked() { :; }
    started() { :; }
    rm -rf "$place" "$folder" "$work/said"
    mkdir "$place" "$folder"
    app "$1" "$2" "$place" "${3:-}"
}
# The old process, step by step. What a case does meanwhile: `unpacked` after the check, `started` when the new copy waits.
update() {
    local input="$work/input.$RANDOM" process
    mkfifo "$input"
    "$place/Update Check.app/Contents/MacOS/check" --update "$work/first.zip" "$version" "$folder" <"$input" >"$work/said" &
    process=$!
    exec 7>"$input"
    for _ in {1..50}; do [ -d "$folder/new" ] || ! kill -0 $process 2>/dev/null || sleep 0.1; done
    sleep 0.7
    unpacked
    echo >&7 2>/dev/null || true
    sleep 0.7
    started
    echo >&7 2>/dev/null || true
    exec 7>&-
    wait $process || true
    cat "$work/said"
}
said() { # <lines>
    for _ in {1..50}; do [ "$(cat "$place/started.txt" 2>/dev/null | wc -l)" -ge "$1" ] && break; sleep 0.2; done
    paste -sd, "$place/started.txt" | sed 's/ *,/,/g; s/ *$//'
}
there() { plutil -extract CFBundleShortVersionString raw "$place/Update Check.app/Contents/Info.plist"; }
trap '' PIPE

archive "$version" first
fresh 0.0.9 first
started() { check 'nothing happens while the old one runs' 0.0.9 "$(there)"; }
update
check 'replaced after it has ended, then started' "0.0.9 ends,$version starts" "$(said 2)"
check 'the new one is in its place' "$version" "$(there)"
check 'the old one is kept in the data folder' 0.0.9 "$(plutil -extract CFBundleShortVersionString raw "$folder"/new/*/*.app/Contents/Info.plist)"
check 'nothing else is beside it' 'Update Check.app started.txt' "$(LC_ALL=C ls -A "$place" | paste -sd' ' -)"
check 'nobody else can open that folder' 700 "$(stat -f %Lp "$folder/new")"
codesign --verify --strict "$place/Update Check.app" && check 'its signature holds' 1 1

fresh 0.0.9 first "$preset"
"$place/Update Check.app/Contents/MacOS/check"
update
check 'the neutral build replaces a preset and keeps its server' \
    "0.0.9 starts with $server,0.0.9 ends,$version starts with $server" "$(said 3)"
cmp -s "$program" "$preset" && check 'the preset is another program' other same

fresh 0.0.9 first
started() { rm -rf "$place/Update Check.app"; app 9.9.9 first "$place"; }
update
check 'a newer one put there meanwhile is only started' '0.0.9 ends,9.9.9 starts' "$(said 2)"
fresh 0.0.9 first
started() { rm -rf "$place/Update Check.app"; app 0.0.8 first "$place"; }
update
check 'any other one too' '0.0.9 ends,0.0.8 starts' "$(said 2)"

fresh 0.0.9 first
unpacked() { local new; new="$(ls -d "$folder"/new/*)"; rm -rf "${new:?}"/*.app; app "$version.1" first "$new"; }
check 'another copy in the data folder, with the same certificate' 'The update did not pass the check of its signature.' "$(update)"
fresh 0.0.9 first
started() { local new; new="$(ls -d "$folder"/new/*)"; rm -rf "${new:?}"/*.app; app "$version.1" first "$new"; }
update
check 'the same after the start of the new one' '0.0.9 ends,0.0.9 starts --not-updated' "$(said 2)"

fresh 0.0.9 second
check 'another certificate' refused "$(update)"
fresh 0.0.9 -
check 'an application without a certificate' refused "$(update)"
fresh 0.0.9 first
chmod a-w "$place"
check 'a folder that is not writable' refused "$(update)"
chmod u+w "$place"
fresh 0.0.9 first
chmod g+w "$place/Update Check.app"
check 'an application others can change' refused "$(update)"
check 'nothing is changed then' 0.0.9 "$(there)"
if [ "$(stat -f %d "$PWD")" != "$(stat -f %d "$HOME")" ]; then
    place="$(mktemp -d "$PWD/target/update-check.XXXXXX")/Applications"
    fresh 0.0.9 first
    check 'an application on another disk' refused "$(update)"
    rm -rf "$(dirname "$place")"
fi
exit "$failed"
