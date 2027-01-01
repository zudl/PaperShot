#!/bin/bash
# Inside the container: desk.sh <gnome|kde|x11> <package, without -linux-….deb> <command ...>.
# Two monitors 1920x1080, scaled 1 and 1.5; X11 has one.
set -uo pipefail
if [ "$(id -u)" = 0 ]; then
    install -d -o ubuntu -m 700 /run/user/1000
    install -d -o ubuntu /out/logs
    install -d -m 1777 /tmp/.X11-unix
    install -d /run/dbus && dbus-daemon --system --fork 2>/dev/null
    python3 -m dbusmock --system --template logind >/dev/null 2>&1 &
    until busctl --system status org.freedesktop.login1 >/dev/null 2>&1; do sleep 0.1; done
    package="/src/client/target/dist/$2-linux-$(dpkg --print-architecture).deb"
    if [ -e "$package" ]; then dpkg -i "$package" || exit 2; else echo "not installed: no $package" >&2; fi
    [ ! -e /dev/dri ] || chmod 666 /dev/dri/*
    exec runuser -u ubuntu -- env HOME=/home/ubuntu USER=ubuntu LANG=C.UTF-8 XDG_RUNTIME_DIR=/run/user/1000 \
        dbus-run-session -- setsid --wait "$0" "$@" 3>&2 2>/out/logs/session.log
fi

exec 2>&3 3>&-
desk="$1"; shift 2
logs=/out/logs
background() { local name="$1"; shift; "$@" >"$logs/$name.log" 2>&1 & }
ready() { # <what> <command ...>
    local what="$1" start=$SECONDS; shift
    until "$@" >/dev/null 2>&1; do
        [ $((SECONDS - start)) -lt 25 ] || { echo "$desk: no $what in 25 s, see $logs" >&2; exit 2; }
        sleep 0.2
    done
}
owned() { ready "$1" gdbus call --session --timeout 3 --dest org.freedesktop.DBus --object-path / --method org.freedesktop.DBus.GetNameOwner "$1"; }

export XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY=wayland-0 LIBGL_ALWAYS_SOFTWARE=1
case "$desk" in
    gnome) export XDG_CURRENT_DESKTOP=ubuntu:GNOME XDG_SESSION_DESKTOP=ubuntu GNOME_SHELL_SESSION_MODE=ubuntu ;;
    kde) export XDG_CURRENT_DESKTOP=KDE XDG_SESSION_DESKTOP=KDE KDE_FULL_SESSION=true KDE_SESSION_VERSION=6 XDG_MENU_PREFIX=plasma- ;;
    x11) unset WAYLAND_DISPLAY; export XDG_SESSION_TYPE=x11 XDG_CURRENT_DESKTOP=X-Generic DISPLAY=:9 ;;
    *) echo "unknown desktop: $desk" >&2; exit 2 ;;
esac
dbus-update-activation-environment --all >/dev/null 2>&1
background pipewire pipewire
background wireplumber wireplumber
background pulse pipewire-pulse
ready sound pactl info
pactl load-module module-null-sink sink_name=l2 >/dev/null && pactl set-default-sink l2
printf '\n' | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>"$logs/keyring.log"

case "$desk" in
    gnome)
        gsettings set org.gnome.shell welcome-dialog-last-shown-version 999
        gsettings set org.gnome.desktop.session idle-delay 0
        # Set before the start: a change during its animation leaves its panel and wallpapers in the wrong places.
        mkdir -p ~/.config
        {
            echo '<monitors version="2"><configuration><layoutmode>logical</layoutmode>'
            for monitor in "0 0 1 <primary>yes</primary>" "1 1920 1.5"; do
                read -r number x scale primary <<<"$monitor"
                echo "<logicalmonitor><x>$x</x><y>0</y><scale>$scale</scale>$primary<monitor><monitorspec>" \
                    "<connector>Meta-$number</connector><vendor>MetaVendor</vendor><product>MetaVirtualMonitor</product>" \
                    "<serial>0x0$number</serial></monitorspec><mode><width>1920</width><height>1080</height>" \
                    "<rate>60.000</rate></mode></monitor></logicalmonitor>"
            done
            echo '</configuration></monitors>'
        } >~/.config/monitors.xml
        background desktop gnome-shell --headless --wayland-display "$WAYLAND_DISPLAY" \
            --virtual-monitor 1920x1080 --virtual-monitor 1920x1080
        owned org.gnome.Shell
        ;;
    kde)
        background desktop kwin_wayland --virtual --width 1920 --height 1080 --output-count 2 \
            --socket "$WAYLAND_DISPLAY" --xwayland --no-lockscreen
        owned org.kde.KWin
        ready scale kscreen-doctor output.Virtual-1.scale.1.5
        background shell plasmashell
        owned org.kde.plasmashell
        ;;
    x11)
        background desktop Xvfb "$DISPLAY" -screen 0 1920x1080x24
        ready X xdpyinfo
        background wm openbox
        xsetroot -solid '#336699'
        ;;
esac
if [ "$desk" != x11 ]; then # XWayland, which starts with its first program
    ready XWayland compgen -G '/tmp/.X11-unix/X*'
    display=(/tmp/.X11-unix/X*)
    export DISPLAY=":${display[0]##*X}"
    # Only GNOME asks for a cookie.
    if [ "$desk" = gnome ]; then
        XAUTHORITY="$(compgen -G "$XDG_RUNTIME_DIR/.mutter-Xwaylandauth.*")"
        export XAUTHORITY
        # Its session starts it: it tells X11 programs their scale.
        background xsettings /usr/libexec/gsd-xsettings
        ready 'scale for X11' sh -c 'xrdb -query | grep Xft.dpi'
    fi
    dbus-update-activation-environment --all 2>/dev/null
fi
background hand /bed/hand.py serve
ready hand test -S "$XDG_RUNTIME_DIR/hand"
"$@"
status=$?
trap '' TERM
kill 0
exit "$status"
