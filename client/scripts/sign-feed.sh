#!/bin/bash
# sign-feed.sh <feed directory> <minisign secret key>
# Use the same BRANDING as package.sh. Include each archive or executable and its .build file.
# Read the password from stdin. The installer of Windows is checked, not signed: only people take it.
set -euo pipefail
[ $# -eq 2 ] && [ -d "$1" ] && [ -f "$2" ] || { sed -n '2,4p' "$0"; exit 2; }
given="$(cd "$1" && pwd)" key="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
cd "$(dirname "$0")/.."
. scripts/brand.sh
[ -z "$brand_preset" ] || { echo "a preset is updated by the releases of the neutral build" >&2; exit 2; }
[ -n "$BRAND_UPDATES" ] || brand_wrong BRAND_UPDATES "required for updates"
[[ "$brand_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "$brand_version: only x.y.z is offered as an update" >&2; exit 2; }
command -v minisign >/dev/null || { echo "minisign is missing: https://jedisct1.github.io/minisign/" >&2; exit 2; }
work="$(mktemp -d)"
trap 'rm -rf "${work:?}"' EXIT
# What is checked is what is signed, whatever happens to the given files meanwhile.
folder="$work/checked"
mkdir "$folder"

wrong() { echo "$file: $1" >&2; exit 1; }
check_macos() {
    local app told info pair
    [ "$(uname)" = Darwin ] || wrong "is checked and signed on a Mac"
    ditto -x -k "$folder/$file" "$work/macos"
    app="$(find "$work/macos" -maxdepth 2 -name '*.app')"
    [ -d "$app" ] || wrong "has no application in it"
    info="$app/Contents/Info.plist"
    for pair in "CFBundleIdentifier=$BRAND_ID" "CFBundleShortVersionString=$brand_version"; do
        [ "$(plutil -extract "${pair%%=*}" raw "$info")" = "${pair#*=}" ] || wrong "does not say \"$pair\""
    done
    told="$(lipo -archs "$app/Contents/MacOS/$(plutil -extract CFBundleExecutable raw "$info")")"
    [[ " $told " == *" arm64 "* && " $told " == *" x86_64 "* ]] || wrong "is not for both processors"
    codesign --verify --strict --all-architectures "$app" || wrong "its signature is broken"
    told="$(codesign -d -r- "$app" 2>/dev/null)"
    [[ "$told" == *"designated => "* && "$told" != *cdhash* ]] || wrong "without a certificate no version can replace another"
}

check_linux() { # <architecture>
    local told
    told="$(tar -xOf "$folder/$file" control.tar.xz | tar -xOf - ./control)" || wrong "is not a package of client/linux/scripts/deb.sh"
    for line in "Package: $BRAND_ID" "Version: $brand_version" "Architecture: $1"; do
        grep -qxF "$line" <<<"$told" || wrong "does not say \"$line\""
    done
}

# Caches and running updates hold the old bytes: under the same name they would not fit the new manifest.
check_published() {
    local status
    status="$(curl -sSL --max-time 300 -o "$work/published" -w '%{http_code}' "$BRAND_UPDATES/$file")" ||
        wrong "$BRAND_UPDATES does not tell whether it is out already"
    case "$status" in
        404) ;;
        200) cmp -s "$work/published" "$folder/$file" || wrong "is out already with other bytes: raise the version" ;;
        *) wrong "$BRAND_UPDATES answers $status, not whether it is out already" ;;
    esac
}

manifests=()
for system in macos windows setup linux linux-arm64; do
    file="$(brand_feed_file "$system")"
    if [ ! -f "$given/$file" ]; then
        if [ "$system" = setup ]; then
            echo "note: no $file, no installer to offer" >&2
        else
            echo "note: no $file, the update is not for $system" >&2
        fi
        continue
    fi
    cp "$given/$file" "$given/$file.build" "$folder/"
    brand_record "$system" "$folder/$file" | diff "$folder/$file.build" - >&2 || wrong "was built with another branding, or changed since"
    check_published
    [ "$system" != setup ] || continue
    arch=x64
    case "$system" in
        macos) arch=universal; check_macos ;;
        linux) check_linux amd64 ;;
        linux-arm64) arch=arm64; check_linux arm64 ;;
    esac
    printf '{"edition":"%s","system":"%s","arch":"%s","version":"%s","file":"%s","size":%d,"sha256":"%s"}\n' \
        "$BRAND_ID" "$system" "$arch" "$brand_version" "$file" "$(wc -c <"$folder/$file")" \
        "$(openssl dgst -sha256 -r "$folder/$file" | cut -d' ' -f1)" >"$work/update-$system.json"
    manifests+=("$work/update-$system.json")
done
[ "${#manifests[@]}" -gt 0 ] || { echo "nothing to sign in $given" >&2; exit 1; }
minisign -S -s "$key" -t "$BRAND_ID $brand_version" -m "${manifests[@]}" >/dev/null
for manifest in "${manifests[@]}"; do
    minisign -V -H -q -P "$BRAND_UPDATE_KEY" -m "$manifest" || { echo "$key is not the key of BRAND_UPDATE_KEY" >&2; exit 1; }
done
for manifest in "${manifests[@]}"; do cp "$manifest" "$manifest.minisig" "$given/"; done
echo "signed     $given, for $BRAND_UPDATES/"
