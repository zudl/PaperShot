#!/bin/bash
# deb.sh <folder with the licences> <folder for the package>: for the processor of TARGET, a Rust target; without it, for this one.
set -euo pipefail
texts="$(cd "$1" && pwd)" dist="$(cd "$2" && pwd)"
for text in LICENSE THIRD_PARTY.md; do
    [ -f "$texts/$text" ] || { echo "no $text in $texts" >&2; exit 1; }
done
cd "$(dirname "$0")/../.."
. scripts/brand.sh

target="${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
case "$target" in
    x86_64-*) arch=amd64 ;;
    aarch64-*) arch=arm64 ;;
    *) echo "no package for $target" >&2; exit 2 ;;
esac
brand_flags
cargo build --release --locked -p papershot-linux --bins --target "$target" --target-dir target/package

stage="$(mktemp -d)"
trap 'rm -rf "${stage:?}"' EXIT
root="$stage/root" own="usr/lib/$BRAND_ID" share="usr/share"
for program in papershot papershot-media; do
    install -D "target/package/$target/release/$program" "$root/$own/$program"
done
brand_check "$root/$own/papershot"
for text in "$texts"/*; do
    case "$text" in
        */LICENSE) install -D -m 644 "$text" "$root/$share/doc/$BRAND_ID/copyright" ;;
        *) install -D -m 644 "$text" "$root/$share/doc/$BRAND_ID/$(basename "$text")" ;;
    esac
done
install -D -m 644 "${BRAND_LINUX_ICON:-assets/app.svg}" "$root/$share/icons/hicolor/scalable/apps/$BRAND_ID.svg"
for icon in tray:symbolic tray-recording:recording-symbolic tray-update:update-symbolic; do
    install -D -m 644 "linux/icons/${icon%%:*}.svg" "$root/$share/icons/hicolor/scalable/status/$BRAND_ID-${icon#*:}.svg"
done
# The name of this file is the id for the portals. KWin finds it by the program, and gives it the pictures of the screen.
install -d "$root/$share/applications"
cat >"$root/$share/applications/$BRAND_ID.desktop" <<END
[Desktop Entry]
Type=Application
Name=$BRAND_NAME
Comment=Screenshots and recordings
Exec=/$own/papershot
Icon=$BRAND_ID
Categories=Utility;Graphics;
StartupWMClass=$BRAND_ID
X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2
END

# Wants a source package around it; reads only the programs.
mkdir -p "$stage/debian" "$root/DEBIAN"
printf 'Source: %s\n\nPackage: %s\nArchitecture: %s\n' "$BRAND_ID" "$BRAND_ID" "$arch" >"$stage/debian/control"
needs() { (cd "$stage" && dpkg-shlibdeps -O "root/$own/$1" 2>/dev/null) | sed -n 's/^shlibs:Depends=//p'; }
depends="$(needs papershot)"
media="$(needs papershot-media)"
[ -n "$depends" ] && [ -n "$media" ] || { echo "dpkg-shlibdeps found no packages" >&2; exit 1; }
depends="$(printf '%s, %s' "$depends" "$media" | sed 's/, /\n/g' | sort -u | paste -sd, - | sed 's/,/, /g')"
cat >"$root/DEBIAN/control" <<END
Package: $BRAND_ID
Version: ${brand_version/-/\~}
Architecture: $arch
Maintainer: $BRAND_NAME <noreply@$(awk -F. '{ for (i = NF; i > 1; i--) printf "%s.", $i; print $1 }' <<<"$BRAND_ID")>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $depends, xdg-desktop-portal
Recommends: xwayland, gstreamer1.0-pipewire, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-libav
Section: graphics
Priority: optional
Description: Screenshots and recordings
 Captures screenshots and screen recordings, annotates them, and shares them by link.
END
brand_private "$root"
package="$dist/$(brand_title)-linux-$arch.deb"
dpkg-deb -Zxz --build --root-owner-group "$root" "$package" >/dev/null
brand_summary none "$package"
system=linux
[ "$arch" = amd64 ] || system=linux-arm64
brand_feed "$system" "$package"
