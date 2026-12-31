<div align="center">
  <img src="client/assets/app.svg" alt="PaperShot" width="80" height="80">
  <h1>PaperShot</h1>
  <p><strong>Capture, mark up, hit Enter, paste.</strong></p>
  <p>Native screenshots, MP4 and GIF recording and markup for macOS and Windows, early for Ubuntu. Links from a server of your own, if you want them.</p>
  <p>
    <a href="#install">Install</a> ·
    <a href="#features">Features</a> ·
    <a href="#privacy">Privacy</a> ·
    <a href="#self-hosting">Self-hosting</a> ·
    <a href="#build">Build</a>
  </p>
</div>

![The editor after a capture](docs/images/editor-dark.png)

> **Early project.** Builds are not signed by Apple or Microsoft, so the system warns at the first start. Windows with monitors of different scale is lightly tested. Linux is new and tried on virtual desktops only.

## Install

| System | |
|---|---|
| macOS 15 or later | `PaperShot-…-macos-universal.zip` from [Releases](https://github.com/zudl/PaperShot/releases) |
| Windows 10 (19041) or later, x64 | `PaperShot-…-windows-x64-setup.zip` from there |
| Ubuntu, Kubuntu 26.04 or later | `PaperShot-…-linux-amd64.deb` (ARM: `arm64`) from there, then `sudo apt install ./PaperShot-….deb` |

- **macOS:** unzip, move the app to Applications, open it. macOS refuses: press **Done**, not **Move to Trash**, then **System Settings → Privacy & Security → Open Anyway**. It asks for Screen Recording at the first capture.
- **Windows:** unzip, start the setup, choose **More info → Run anyway**. With Smart App Control on, Windows 11 blocks the app and has no such button. No administrator rights are needed; uninstalling keeps captures, settings and sign-in.

No window opens: the icon is in the menu bar or the tray. The app starts at login; **Settings → General** turns that off.

**First capture:** press `⌥⌘5` (`Ctrl+Alt+5` on Windows and Linux) and drag over an area. The picture is on the clipboard and open in the editor. Mark it, press `Enter`, paste.

## Features

- **Capture** an area, a window with its shadow and transparency, or the screen. Every shortcut can be changed.
- **Mark up** with arrows, shapes, pen, text, highlighter, numbered steps, blur, mosaic, solid redaction and crop. Marks stay editable. The **Drag me** tab pulls the file into any app.
- **Record** an area as MP4 or GIF, with system sound and microphone if you switch them on, and trim it without touching the original.
- **Library:** one list of this computer and your server, with what is where, filters and a clean-up. A capture stays for half a year, then goes to the Trash (is erased if the same file is in the cloud) unless you marked it **Keep**. **Save** writes a file to `Pictures/PaperShot` or `Movies/PaperShot` (`Videos` on Windows and Linux).

![Recording player and trim slider](docs/images/recording.png)

**Not on Linux yet:** capturing a single window (a click takes the screen), highlighted clicks, updating itself: a new version is downloaded and checked, you install the package. While a whole screen is recorded there is no **Stop** button: use the tray icon or `Ctrl+Alt+9`.

## Privacy

- **Redacting:** the clipboard gets the picture at once, before you mark it. After redacting press `Enter` to copy it again; `Esc` leaves the old copy on the clipboard. To mark first, use **Annotate on Screen** (`⌥⌘8`, `Ctrl+Alt+8`). Redacted files carry nothing of what was underneath, but the Library keeps the original on your computer, so that you can edit it.
- **Uploading** happens only when you press it. Later edits do not change what is online.
- **A link opens for anyone who has it**, for 30 days by default. The server can [require a sign-in](server/.env.example).
- **Network:** capturing and editing work offline, without an account. Releases look for a signed update on GitHub a minute after the start and daily, or on your server when GitHub does not answer, and download it; **Settings → General** turns that off. A connected server is asked for your list when you open the Library, daily for its addresses and told your system and app version, until you disconnect.

## Self-hosting

One small container: SQLite and plain files in one folder, resumable uploads, expiring links, a web library, a space limit for each person. People sign in with Google or another OpenID Connect provider; you list the domains or addresses that may.

[Try it on your computer in five minutes, then put it online](docs/server.md#deploy). In the app, enter its address in **Settings → Advanced**. Its page **Devices** can offer the app for every system.

## Build

With [rustup](https://rustup.rs/):

```bash
cd client
cargo run -p papershot-mac    # macOS
cargo run -p papershot-win    # Windows
```

Requirements, packages, server and tests: [BUILDING.md](BUILDING.md). Your own name, icon and server built in: [branded builds](docs/branding.md).

## Contributing

[Issues](https://github.com/zudl/PaperShot/issues) and pull requests are welcome: start with [CONTRIBUTING.md](CONTRIBUTING.md). Security problems go [here](SECURITY.md).

## License

[MIT](LICENSE). Every package carries the notices of the libraries in it.
