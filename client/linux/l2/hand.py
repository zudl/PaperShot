#!/usr/bin/bed-hand
"""Mouse, keyboard and picture of the desktop, by the means each one has.

hand.py key ctrl+alt+5 | type text | click x y | drag x y x y | shot file.png | serve
Points of the whole desktop. bed-hand is a copy of python3 with the KDE permissions of a desktop file.
"""
import json
import os
import socket
import subprocess
import sys
import time

DESK = os.environ["XDG_CURRENT_DESKTOP"]
CODES = {"esc": 1, "tab": 15, "enter": 28, "ctrl": 29, "shift": 42, "alt": 56, "space": 57, "super": 125, "print": 99,
         "left": 105, "right": 106, "up": 103, "down": 108, ".": 52, "-": 12, " ": 57}
for first, row in ((2, "1234567890"), (16, "qwertyuiop"), (30, "asdfghjkl"), (44, "zxcvbnm")):
    CODES |= {key: first + i for i, key in enumerate(row)}


class X11:
    def run(self, *args):
        subprocess.run(["xdotool", *map(str, args)], check=True)

    def move(self, x, y):
        self.run("mousemove", int(x), int(y))

    def button(self, down):
        self.run("mousedown" if down else "mouseup", 1)

    def code(self, code, down):
        self.run("keydown" if down else "keyup", code + 8)

    def shot(self, path):
        from PIL import ImageGrab
        ImageGrab.grab(xdisplay=os.environ["DISPLAY"]).save(path)


class Bus:
    def __init__(self):
        from gi.repository import Gio, GLib
        self.gio, self.glib = Gio, GLib
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION)

    def call(self, name, path, interface, method, signature=None, *args):
        body = self.glib.Variant(signature, args) if signature else None
        return self.bus.call_sync(name, path, interface, method, body, None, 0, 10000, None).unpack()


class Gnome(Bus):
    device = None

    def remote(self, method, signature=None, *args):
        name = "org.gnome.Mutter.RemoteDesktop"
        if not self.device:
            self.device, = self.call(name, "/org/gnome/Mutter/RemoteDesktop", name, "CreateSession")
            ident = self.call(name, self.device, "org.freedesktop.DBus.Properties", "Get", "(ss)",
                              name + ".Session", "SessionId")[0]
            cast = "org.gnome.Mutter.ScreenCast"
            session, = self.call(cast, "/org/gnome/Mutter/ScreenCast", cast, "CreateSession", "(a{sv})",
                                 {"remote-desktop-session-id": self.glib.Variant("s", ident)})
            self.stream, = self.call(cast, session, cast + ".Session", "RecordArea", "(iiiia{sv})", 0, 0, 16, 16, {})
            self.call(name, self.device, name + ".Session", "Start")
            time.sleep(0.3)
        args = [self.stream if arg is None else arg for arg in args]
        self.call(name, self.device, name + ".Session", method, signature, *args)

    def move(self, x, y):
        self.remote("NotifyPointerMotionAbsolute", "(sdd)", None, x, y)

    def button(self, down):
        self.remote("NotifyPointerButton", "(ib)", 0x110, down)

    def code(self, code, down):
        self.remote("NotifyKeyboardKeycode", "(ub)", code, down)

    def leave_overview(self):
        place = "org.gnome.Shell", "/org/gnome/Shell", "org.freedesktop.DBus.Properties"
        quiet = 0
        while quiet < 5:
            active = self.call(*place, "Get", "(ss)", "org.gnome.Shell", "OverviewActive")[0]
            quiet = 0 if active else quiet + 1
            if active:
                self.call(*place, "Set", "(ssv)", "org.gnome.Shell", "OverviewActive", self.glib.Variant("b", False))
            time.sleep(0.2)

    def shot(self, path):
        # The shell answers only the owners of a few names.
        self.call("org.freedesktop.DBus", "/", "org.freedesktop.DBus", "RequestName", "(su)", "org.gnome.SettingsDaemon.MediaKeys", 0)
        shell = "org.gnome.Shell.Screenshot"
        done, _ = self.call("org.gnome.Shell", "/org/gnome/Shell/Screenshot", shell, "Screenshot", "(bbs)",
                            True, False, os.path.abspath(path))
        assert done


class Kde(Bus):
    device = None

    def fake(self):
        if not self.device:
            sys.path.insert(0, "/opt/protocols")
            sys.path.insert(0, "/opt")
            from protocols.fake_input import OrgKdeKwinFakeInput
            from pywayland.client import Display
            self.display = Display()
            self.display.connect()
            registry = self.display.get_registry()

            def found(registry, ident, name, version):
                if name == "org_kde_kwin_fake_input":
                    self.device = registry.bind(ident, OrgKdeKwinFakeInput, min(version, 4))
            registry.dispatcher["global"] = found
            self.display.roundtrip()
            assert self.device, "KWin does not offer fake_input to bed-hand"
            self.device.authenticate("l2", "test bed")
        return self.device

    def move(self, x, y):
        self.fake().pointer_motion_absolute(x, y)
        self.display.roundtrip()

    def button(self, down):
        self.fake().button(0x110, int(down))
        self.display.roundtrip()

    def code(self, code, down):
        self.fake().keyboard_key(code, int(down))
        self.display.roundtrip()

    def shot(self, path, own=True):
        from PIL import Image
        read, write = os.pipe()
        files = self.gio.UnixFDList.new()
        files.append(write)
        os.set_inheritable(read, True)
        child = subprocess.Popen(["cat"], stdin=read, stdout=subprocess.PIPE)
        os.close(read)
        name = "org.kde.KWin.ScreenShot2"
        options = {"include-cursor": self.glib.Variant("b", True), "native-resolution": self.glib.Variant("b", True)}
        if own:  # KWin leaves out the windows of the caller unless told
            options["hide-caller-windows"] = self.glib.Variant("b", False)
        body = self.glib.Variant("(a{sv}h)", (options, 0))
        answer = self.bus.call_with_unix_fd_list_sync("org.kde.KWin", "/org/kde/KWin/ScreenShot2", name,
                                                      "CaptureWorkspace", body, None, 0, 10000, files, None)[0].unpack()[0]
        os.close(write)
        del files
        data = child.communicate()[0]
        Image.frombuffer("RGB", (answer["width"], answer["height"]), data, "raw", "BGRX", answer["stride"], 1).save(path)


def act(hand, action, *args):
    def press(chord):
        codes = [CODES[key] for key in chord.split("+")]
        for code in codes:
            hand.code(code, True)
            time.sleep(0.03)
        for code in reversed(codes):
            hand.code(code, False)
            time.sleep(0.03)

    if action == "key":
        press(*args)
    elif action == "type":
        for letter in args[0]:
            press(letter)
    elif action == "shot":
        hand.shot(args[0])
    elif action in ("click", "drag"):
        points = [float(arg) for arg in args]
        hand.move(*points[:2])
        time.sleep(0.1)
        hand.button(True)
        time.sleep(0.1)
        if action == "drag":
            for step in range(1, 31):
                hand.move(*(a + (b - a) * step / 30 for a, b in zip(points[:2], points[2:])))
                time.sleep(0.03)
            time.sleep(0.3)
        hand.button(False)
        time.sleep(0.1)
    else:
        raise ValueError(action)


def settle(hand):
    """Two equal pictures in a row: the desktop has drawn itself."""
    from PIL import Image
    last, end = None, time.time() + 25
    while time.time() < end:
        try:
            hand.shot("/out/settle.png")
            now = Image.open("/out/settle.png").tobytes()
            if now == last and len(set(now[::9973])) > 1:
                return
            last = now
        except Exception as error:
            last = error
        time.sleep(0.5)
    sys.exit(f"the desktop does not settle: {last if isinstance(last, Exception) else 'still changing or blank'}")


def serve(address):
    """One mouse and one keyboard for the whole session, as on a table: a desktop drops the first events of a new one."""
    hand = X11() if DESK == "X-Generic" else Kde() if DESK == "KDE" else Gnome()
    settle(hand)
    hand.move(900, 900)
    if DESK == "ubuntu:GNOME":
        # Ubuntu's dock hides the overview of the start but leaves it holding the input, and a new mouse
        # begins in the hot corner that opens it.
        time.sleep(0.5)
        hand.leave_overview()
        # The first key of a new keyboard is lost.
        hand.code(CODES["shift"], True)
        hand.code(CODES["shift"], False)
    server = socket.create_server(address, family=socket.AF_UNIX)
    while True:
        with server.accept()[0] as client:
            try:
                act(hand, *json.loads(client.makefile().readline()))
                answer = ""
            except Exception as error:
                answer = f"{type(error).__name__}: {error}"
            client.sendall(answer.encode())


def ask(address, args):
    with socket.socket(socket.AF_UNIX) as client:
        client.connect(address)
        client.sendall(json.dumps(args).encode() + b"\n")
        return client.makefile().read()


if __name__ == "__main__":
    place = os.environ["XDG_RUNTIME_DIR"] + "/hand"
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    sys.exit(serve(place) if sys.argv[1] == "serve" else ask(place, sys.argv[1:]) or 0)
