#!/bin/bash
set -euo pipefail
umask 077

profile=release universal=
for argument in "$@"; do
    case "$argument" in
        release | debug) profile="$argument" ;;
        --universal) universal=1 ;;
        *) echo "Usage: $0 [release|debug] [--universal]" >&2; exit 2 ;;
    esac
done

cd "$(dirname "$0")/../.."
. scripts/brand.sh
export CARGO_TARGET_DIR="$PWD/target"
output="$CARGO_TARGET_DIR/$profile/$BRAND_NAME.app"
if [ -d "$output" ]; then
    there="$(plutil -extract CFBundleIdentifier raw "$output/Contents/Info.plist")"
    # Another id is another application, and the permissions of the system belong to it.
    [ "$there" = "$BRAND_ID" ] || { echo "$output is $there, not $BRAND_ID: move it away first, or set BRANDING" >&2; exit 2; }
fi

brand_mac_identity

export MACOSX_DEPLOYMENT_TARGET=15.0
brand_flags
cargo_args=(build --locked -p papershot-mac)
[ "$profile" = debug ] || cargo_args+=(--release)
built=("$CARGO_TARGET_DIR/$profile/papershot-mac")
if [ -n "$universal" ]; then
    built=()
    for target in aarch64-apple-darwin x86_64-apple-darwin; do
        [ -d "$(rustc --print sysroot)/lib/rustlib/$target/lib" ] ||
            { echo "missing target: rustup target add $target" >&2; exit 1; }
        cargo_args+=(--target "$target")
        built+=("$CARGO_TARGET_DIR/$target/$profile/papershot-mac")
    done
fi
cargo "${cargo_args[@]}"

stage="$(mktemp -d "$CARGO_TARGET_DIR/.bundle.XXXXXX")"
trap 'rm -rf "${stage:?}"' EXIT
app="$stage/$BRAND_NAME.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$CARGO_TARGET_DIR/$profile"
lipo -create "${built[@]}" -output "$app/Contents/MacOS/papershot-mac"
[ "$profile" = debug ] || brand_check "$app/Contents/MacOS/papershot-mac"
cp "${BRAND_MAC_ICON:-mac/bundle/app.icns}" "$app/Contents/Resources/app.icns"
info="$app/Contents/Info.plist"
cp mac/bundle/Info.plist "$info"
for pair in "CFBundleIdentifier=$BRAND_ID" "CFBundleName=$BRAND_NAME" "CFBundleShortVersionString=$brand_version" \
    "CFBundleVersion=$brand_version" "NSHumanReadableCopyright=$BRAND_NAME"; do
    plutil -insert "${pair%%=*}" -string "${pair#*=}" "$info"
done
# For whoever it is handed to: the umask is for the stage.
chmod -R go+rX "$app"
brand_mac_sign "$app"

dirty="$(git status --porcelain -- . 2>/dev/null || echo unknown)"
commit="$(git rev-parse HEAD 2>/dev/null || echo unknown)${dirty:+-dirty}"
rm -rf "${output:?}" "${CARGO_TARGET_DIR:?}/${profile:?}/$BRAND_NAME.commit"
mv "$app" "$output"
echo "$commit" >"$CARGO_TARGET_DIR/$profile/$BRAND_NAME.commit"
brand_summary "$signature" "$output"
