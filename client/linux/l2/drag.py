#!/usr/bin/bed-probe
"""drag.py: a green Wayland window to drop a file on. Tells on stdout what it got."""
import time

import gi
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, GLib, Gtk


def tell(*what):
    print(f"{time.monotonic():.3f}", "target", *what, flush=True)


win = Gtk.Window(title="target", default_width=300, default_height=200)
css = Gtk.CssProvider()
css.load_from_string("window { background: rgb(0, 220, 80); }")
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, 800)
drop = Gtk.DropTarget.new(Gdk.FileList, Gdk.DragAction.COPY)
drop.connect("enter", lambda *_: tell("enter") or Gdk.DragAction.COPY)
drop.connect("leave", lambda *_: tell("leave"))
drop.connect("drop", lambda _, files, x, y: tell("dropped", files.get_files()[0].get_path()) or True)
win.add_controller(drop)
win.present()
tell("open", type(win.get_display()).__name__)
GLib.MainLoop().run()
