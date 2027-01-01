#!/bin/bash
# The Linux client on real desktops, without their screen and without a Linux computer. Needs Docker; `kde` on a Mac also swiftc.
#
#   run.sh build                  the programs for the desktops here, not optimized: /src/client/target/linux/build/debug/papershot
#   run.sh package                .deb for x86_64 and arm64, glibc 2.39, into client/target/dist/
#   run.sh test                   lints, tests and build of core and the Linux shell; scripts/gate.sh does it too
#   run.sh gnome|kde|x11 <command ...>    that desktop with your command, as its user. The repository is /src, results go to /out,
#                                 here client/target/linux/<desktop>/, beside the logs. The package of this version and
#                                 branding in client/target/dist/ is installed first: without it portals and KWin do not
#                                 know the program
#   UBUNTU=26.10 run.sh ...       the newer release, SECONDS_MAX=300: longer than two minutes
#
# Two monitors of 1920x1080, scaled 1 and 1.5 (x11: one); sound goes to the sink "l2", read it from "l2.monitor".
# Your command works the desktop with /bed/hand.py: key ctrl+alt+5 | type text | click x y | drag x y x y | shot /out/now.png
# It cannot show: a GPU and its speed, real monitors and mice, sleep, a login, what other vendors patch.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
target="$root/client/target/linux"
ubuntu="${UBUNTU:-26.04}"
limit="${SECONDS_MAX:-120}"
[ $# -gt 0 ] || { sed -n '2,/^set/p' "$0" | sed '$d; s/^# \{0,1\}//' >&2; exit 2; }
desk="$1"; shift

image() { # <target>: its id; what the build said only when it fails
    local id said failed=
    id="$(mktemp)"
    said="$(docker build --progress plain --iidfile "$id" --target "$1" --build-arg "UBUNTU=$ubuntu" \
        --tag "papershot-l2:$1-$ubuntu" "$here" 2>&1)" || failed=1
    if [ -z "$failed" ]; then cat "$id"; else printf '%s\n' "$said" >&2; fi
    rm "$id"
    [ -z "$failed" ]
}

cargo_in() { # <shell script>
    [ -z "${BRANDING:-}" ] || { echo "BRANDING is outside the image: use client/branding.env, with its files in client/" >&2; exit 2; }
    mkdir -p "$target"
    local built
    built="$(image build)"
    # Another one than the image has: a release names it.
    local toolchain="${RUSTUP_TOOLCHAIN:-stable}" add=
    [ "$toolchain" = stable ] || add="rustup toolchain install $toolchain --profile minimal -c clippy -c rustfmt \
        --target x86_64-unknown-linux-gnu --target aarch64-unknown-linux-gnu;"
    # Not /src: crates have a src/client too, and brand_check would take them for this folder.
    docker run --rm --init -v "$root:/papershot:ro" -v "$root/client/target:/papershot/client/target" \
        -v papershot-l2-cargo:/opt/cargo/registry -w /papershot/client -e CARGO_TARGET_DIR=/papershot/client/target/linux/build \
        -e "CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}" -e "RUSTUP_TOOLCHAIN=$toolchain" "$built" bash -euc "$add $1"
}

in_container() {
    local device=() built
    built="$(image desk)"
    [ ! -e /dev/dri ] || device=(--device /dev/dri)
    docker run --rm --init --cap-add SYS_NICE --security-opt seccomp=unconfined --shm-size 512m --cpus 4 --memory 3g \
        ${device[@]+"${device[@]}"} -v "$root:/src:ro" -v "$out:/out" "$built" \
        timeout -k 5 "$limit" /bed/desk.sh "$desk" "$title" "$@"
}

in_machine() {
    local built cache
    built="$(image machine)"
    cache="$HOME/Library/Caches/papershot-l2/$(echo "$built" "$(cksum <"$here/machine.swift")" | shasum | cut -c1-12)"
    if [ ! -d "$cache" ]; then
        echo "making the virtual machine, once: $cache"
        mkdir -p "$(dirname "$cache")"
        new="$(mktemp -d "$cache.XXXXXX")"
        container="$(docker create "$built")"
        trap 'rm -rf "$new"; docker rm "$container" >/dev/null' EXIT
        docker export "$container" | docker run --rm -i -e LC_ALL=C.UTF-8 -v "$new:/new" "$built" bash -euc \
            'cp /vmlinux /new/; truncate -s 5G /new/disk.img; mke2fs -q -t ext4 -d - /new/disk.img'
        swiftc -O "$here/machine.swift" -o "$new/machine"
        printf '%s' '<plist version="1.0"><dict><key>com.apple.security.virtualization</key><true/></dict></plist>' >"$new/rights"
        codesign --sign - --force --entitlements "$new/rights" "$new/machine"
        mv "$new" "$cache"
        trap - EXIT
        docker rm "$container" >/dev/null
    fi
    disk="$(mktemp "$cache/run.XXXXXX")" # beside the original: only there a copy costs nothing
    trap 'rm -f "$disk"' EXIT
    cp -c "$cache/disk.img" "$disk" 2>/dev/null || cp "$cache/disk.img" "$disk"
    rm -f "$out/status"
    printf '%s\n' "$limit" "$desk" "$title" "$@" >"$out/command"
    "$cache/machine" "$cache/vmlinux" "$disk" "$root" "$out"
    return "$(cat "$out/status" 2>/dev/null || echo 3)"
}

case "$desk" in
    build) cargo_in "cargo build --locked -p papershot-linux" ;;
    package) cargo_in "for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do TARGET=\$target scripts/package.sh; done" ;;
    test)
        cargo_in "cargo clippy --locked -p papershot-core -p papershot-linux --all-targets -- -D warnings
            cargo test --locked --quiet -p papershot-core -p papershot-linux
            cargo build --locked -p papershot-linux"
        ;;
    gnome | kde | x11)
        [ $# -gt 0 ] || { echo "$desk: which command?" >&2; exit 2; }
        title="$(. "$root/client/scripts/brand.sh"; brand_title)"
        out="$target/$desk"
        mkdir -p "$out"
        if [ "$desk" = kde ] && [ "$(uname)" = Darwin ]; then in_machine "$@"; else in_container "$@"; fi
        ;;
    *) echo "unknown: $desk" >&2; exit 2 ;;
esac
