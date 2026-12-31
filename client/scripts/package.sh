#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
[ $# -eq 0 ] || { [ $# -eq 1 ] && [ "$1" = --universal ] && [ "$(uname)" = Darwin ]; } ||
    { echo "Usage: $0 [--universal], which is for macOS only" >&2; exit 2; }
. scripts/brand.sh

title="$(brand_title)"
dist="$PWD/target/dist"
mkdir -p "$dist"
stage="$(mktemp -d "$dist/.stage.XXXXXX")"
trap 'rm -rf "${stage:?}"' EXIT
folder="$stage/$title"
mkdir "$folder"
if [ "$(uname)" = Linux ]; then
    cp ../LICENSE "$folder/"
    python3 ../scripts/third-party.py linux "$folder/THIRD_PARTY.md"
    linux/scripts/deb.sh "$folder" "$dist"
    exit
fi
[ -f ../THIRD_PARTY.md ] || { echo "no THIRD_PARTY.md, which every package carries: scripts/third-party.py" >&2; exit 2; }
cp ../LICENSE ../THIRD_PARTY.md "$folder/"

if [ "$(uname)" = Darwin ]; then
    # One feed for all: an update must run on both processors.
    [ -z "$BRAND_UPDATES" ] || set -- --universal
    mac/scripts/bundle.sh release "$@"
    app="target/release/$BRAND_NAME.app"
    ditto "$app" "$folder/$BRAND_NAME.app"
    codesign --verify --strict "$folder/$BRAND_NAME.app"
    # With the certificate in it.
    brand_private "$folder"
    machine="$(lipo -archs "$app/Contents/MacOS/papershot-mac")"
    case "$machine" in
        *" "*) machine=universal ;;
        x86_64) machine=x64 ;;
    esac
    archive="$dist/$title-macos-$machine.zip"
    brand_mac_zip "$folder" "$archive"
    echo "archive    $archive"
    brand_feed macos "$archive"
    exit
fi

iscc="$(command -v iscc || ls "$(cygpath "$LOCALAPPDATA")/Programs/Inno Setup 6/ISCC.exe" \
    "/c/Program Files (x86)/Inno Setup 6/ISCC.exe" 2>/dev/null | head -1 || true)"
[ -n "$iscc" ] || { echo "Inno Setup 6 is missing (BUILDING.md)" >&2; exit 2; }

# With the C runtime inside: a Windows without Visual Studio may have none.
brand_flags -Ctarget-feature=+crt-static
# An update brings the program alone: the notices go inside it too.
NOTICES="$(cygpath -w "$folder/THIRD_PARTY.md")"
export NOTICES
cargo build --release --locked -p papershot-win --bins --target-dir target/package
exe="$stage/$BRAND_NAME.exe"
cp target/package/release/papershot-win.exe "$exe"
brand_check "$exe"
signature=none
sign() { :; }
if [ -n "$BRAND_WINDOWS_CERTIFICATE" ]; then
    kits="/c/Program Files (x86)/Windows Kits/10/bin"
    signtool="$(command -v signtool || ls -d "$kits"/*/x64/signtool.exe 2>/dev/null | sort -V | tail -1 || true)"
    [ -n "$signtool" ] || brand_wrong BRAND_WINDOWS_CERTIFICATE "signing needs signtool of the Windows SDK"
    stamp=()
    [ -z "$BRAND_WINDOWS_TIMESTAMP" ] || stamp=(/tr "$BRAND_WINDOWS_TIMESTAMP" /td sha256)
    sign() {
        MSYS2_ARG_CONV_EXCL='*' "$signtool" sign /sha1 "$BRAND_WINDOWS_CERTIFICATE" /fd sha256 \
            ${stamp[@]+"${stamp[@]}"} "$(cygpath -w "$1")"
    }
    signature="$BRAND_WINDOWS_CERTIFICATE${BRAND_WINDOWS_TIMESTAMP:+, timestamp}"
fi
sign "$exe"
brand_private "$exe" "$folder"

icon="$BRAND_WINDOWS_ICON"
if [ -z "$icon" ]; then
    icon="$(cygpath -w "$stage/app.ico")"
    brand_ico win/icons.res >"$stage/app.ico"
fi
setup="${BRAND_NAME// /-}-Setup-$brand_version-x64"
MSYS2_ARG_CONV_EXCL='*' "$iscc" /Qp "/O$(cygpath -w "$stage")" "/F$setup" "/DName=$BRAND_NAME" "/DId=$BRAND_ID" \
    "/DFolder=$BRAND_FOLDER" "/DVersion=$brand_version" "/DNumbers=${brand_version%%-*}" "/DIcon=$icon" \
    "/DProgram=$(cygpath -w "$exe")" "/DTexts=$(cygpath -w "$folder")" "$(cygpath -w "$PWD/win/setup.iss")"
sign "$stage/$setup.exe"
archive="$dist/$title-windows-x64-setup.zip"
rm -f "${archive:?}"
# The tar of Windows; that of Git Bash writes no zip. PowerShell 5 finds no Compress-Archive when 7 started the shell.
"$(cygpath -S)/tar.exe" -a -cf "$(cygpath -w "$archive")" -C "$(cygpath -w "$stage")" "$setup.exe"
brand_summary "$signature" "$archive"
brand_feed windows "$exe"
brand_feed setup "$archive"
