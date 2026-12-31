# Linux

Crate `client/linux`, early. Ubuntu and Kubuntu 26.04 and newer, `.deb`. One X11 program, in Wayland through XWayland; no toolkit.

| File | Does |
|---|---|
| `host`, `canvas`, `dialog` | windows, input, Cairo and Pango |
| `screen`, `exchange` | pictures and streams of the screen, clipboard, dragging |
| `media`, `bin/media.rs` | process `papershot-media`, the only one with GStreamer |
| `app`, `editor`, `trim`, `library`, `ear` | actions, windows of core |
| `tray`, `shortcuts`, `login`, `instance`, `update`, `bus` | desktop services on D-Bus |

- One `papershot-media` per request (`media/wire.rs`), ends with its input. Pictures when they change, else each `HOLD`; 2 s fragments, copied index first at the end. A microphone the system replaces ends the recording.
- Desktop pixels of X11 are not monitor pixels: with several scales XWayland draws everything in the largest. `Monitor::place` maps picture areas to it. Scale: `Xft.dpi`, one for all monitors.
- Pictures: `ScreenShot2` of KWin (the `.desktop` file gives the right), else ScreenCast portal: one frame of each monitor, token per set of monitors in `screen.json`, else its Screenshot. Portal places × one unknown factor = places of XWayland.
- Clipboard: `exchange/server` owns both selections on its own thread and connection. Empty = a password hint: Klipper restores the last content of an empty one.
- Drag: mutter's invisible receiver is taken, not searched under the pointer; after a failed drop it withholds the release. A window hidden during a drag stays mapped with empty shapes: unmapping ends the drag on GNOME.
- Rarely the portal stands still for 6 to 25 s in `OpenPipeWireRemote` (deadlock with itself): wait.
- Portals know the program by the installed `.desktop` file, named as `BRAND_ID`. `bus::register` comes before any other portal call.
- Shortcuts in Wayland: portal GlobalShortcuts, bound once per run, all at once. The system owns the keys, Settings shows its text and opens its page. X11 session: `XGrabKey`. Library is `Ctrl+Alt+4`: KDE never fires Shift with a digit.
- Without that portal: bind `papershot <action id>` by hand. No other arguments.
- Icon: StatusNotifierItem, `com.canonical.dbusmenu`; GNOME needs the AppIndicator extension of Ubuntu.
- Under Wayland the pointer's place is known only over our windows: Capture Screen with several monitors opens a selection.
- Nothing leaves our windows out of a recording: bar and outline lie outside the area. Over a whole monitor there is neither; icon and shortcut stop.
- One process per data folder (`lock`). SIGTERM saves, then ends. Save As…: last folder in `save-folder`.
- Updates: a verified `.deb`, shown; the person installs it.
- `scripts/gate.sh client`; on a desktop: `client/linux/l2/run.sh gnome|kde`. Both in Docker.
- Not covered: other desktops, rotated or hot-plugged monitors, old releases.
