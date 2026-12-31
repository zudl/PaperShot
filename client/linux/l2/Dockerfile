# build: glibc 2.39, both architectures from either host. desk: the desktops of one Ubuntu release.
ARG UBUNTU=26.04
FROM ubuntu:24.04 AS build
ENV DEBIAN_FRONTEND=noninteractive RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    PKG_CONFIG_ALLOW_CROSS=1 \
    PKG_CONFIG_LIBDIR_x86_64_unknown_linux_gnu=/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig \
    PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu=/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig
RUN set -e; \
    own=$(dpkg --print-architecture); \
    case $own in arm64) other=amd64 gcc=x86-64 ;; amd64) other=arm64 gcc=aarch64 ;; *) exit 1 ;; esac; \
    dpkg --add-architecture $other; \
    . /etc/os-release; \
    rm -f /etc/apt/sources.list /etc/apt/sources.list.d/ubuntu.sources; \
    for part in "" -updates -security; do \
        echo "deb [arch=amd64] http://archive.ubuntu.com/ubuntu $VERSION_CODENAME$part main universe"; \
        echo "deb [arch=arm64] http://ports.ubuntu.com/ubuntu-ports $VERSION_CODENAME$part main universe"; \
    done > /etc/apt/sources.list; \
    apt-get update; \
    # python3 by name: else apt on x86_64 takes the arm64 one, whose installation runs it: only Docker Desktop can.
    apt-get install -y --no-install-recommends ca-certificates curl python3 pkg-config clang dpkg-dev gcc gcc-$gcc-linux-gnu \
        $(for arch in amd64 arm64; do \
            for lib in ssl xkbcommon pipewire-0.3 cairo2 pango1.0 gstreamer1.0; do echo lib$lib-dev:$arch; done; \
            echo libgstreamer-plugins-base1.0-0:$arch liborc-0.4-dev:$arch; \
        done) libgstreamer-plugins-base1.0-dev; \
    # Refuses to be installed for two processors, though the files differ in place.
    cd /tmp; apt-get download libgstreamer-plugins-base1.0-dev:$other; dpkg-deb -x libgstreamer-plugins-base*.deb /; rm libgstreamer*.deb; \
    rm -rf /var/lib/apt/lists/*; \
    curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal -c clippy -c rustfmt --default-toolchain stable \
        --target x86_64-unknown-linux-gnu --target aarch64-unknown-linux-gnu; \
    chmod -R a+rwX /opt/cargo

FROM ubuntu:$UBUNTU AS desk
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        dbus dbus-user-session dbus-x11 xdg-utils xdg-desktop-portal xdg-desktop-portal-gtk fonts-dejavu-core \
        python3-gi python3-gi-cairo python3-xlib python3-pywayland python3-pil gir1.2-gtk-4.0 wayland-utils \
        gstreamer1.0-pipewire gstreamer1.0-plugins-base gstreamer1.0-plugins-good gir1.2-gst-plugins-base-1.0 \
        pipewire pipewire-pulse wireplumber pulseaudio-utils gnome-keyring libsecret-tools libnotify-bin wl-clipboard \
        python3-dbusmock at-spi2-core \
        xvfb openbox xdotool xclip x11-utils x11-xserver-utils \
        ubuntu-session gnome-shell-ubuntu-extensions \
        kwin-wayland plasma-workspace plasma-desktop breeze kubuntu-settings-desktop xdg-desktop-portal-kde kscreen \
        plasma-wayland-protocols libwayland-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*
RUN pywayland-scanner -i /usr/share/wayland/wayland.xml /usr/share/plasma-wayland-protocols/fake-input.xml -o /opt/protocols \
    && { id -u ubuntu >/dev/null 2>&1 || useradd -m -u 1000 ubuntu; }
# KWin asks the desktop file of a program for its rights: one copy of python3 per program.
RUN set -e; mkdir -p /src /out; ln -s /src/client/linux/l2 /bed; \
    program() { \
        cp /usr/bin/python3 /usr/bin/$1; \
        printf '%s\n' '[Desktop Entry]' Type=Application Name=$1 Exec=/usr/bin/$1 X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2 $3 \
            > /usr/share/applications/$2.desktop; \
    }; \
    program bed-hand bed-hand X-KDE-Wayland-Interfaces=org_kde_kwin_fake_input; \
    program bed-probe org.example.Probe

RUN apt-get update && apt-get install -y --no-install-recommends \
        gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav libssl3t64 && rm -rf /var/lib/apt/lists/*

# KWin gives pictures only through a DRM device, which the kernel of Docker Desktop lacks: the same desktops with a kernel.
FROM desk AS machine
RUN set -e; apt-get update; apt-get install -y --no-install-recommends kmod e2fsprogs libarchive13t64 zstd; \
    cd /tmp; kernel=$(apt-cache depends linux-image-virtual | grep -oE 'linux-image-[0-9][^ ]*' | head -1); version=${kernel#linux-image-}; \
    apt-get download $kernel linux-modules-$version; for deb in *.deb; do dpkg-deb -x $deb kernel; done; \
    depmod -b kernel/usr $version; \
    for module in vgem virtiofs uinput; do modprobe -S $version -d /tmp/kernel/usr --show-depends $module; done | \
        awk '/^insmod/ { print $2 }' | sort -u | while read -r file; do install -D $file ${file#/tmp/kernel}; done; \
    cp kernel/usr/lib/modules/$version/modules.builtin* kernel/usr/lib/modules/$version/modules.order /usr/lib/modules/$version/; \
    depmod $version; \
    python3 -c 'import gzip, re, struct, subprocess, sys; \
data = open(sys.argv[1], "rb").read(); \
at = data.index(b"MZ\0\0zimg"); \
offset, size = struct.unpack_from("<II", data, at + 8); \
kind = data[at + 24:at + 56].split(b"\0")[0]; \
body = data[at + offset:at + offset + size]; \
open("/vmlinux", "wb").write(subprocess.run([{b"gzip": "gzip", b"zstd": "zstd"}[kind], "-dc"], input=body, stdout=subprocess.PIPE).stdout)' \
        kernel/boot/vmlinuz-$version; \
    rm -rf kernel *.deb /var/lib/apt/lists/*
