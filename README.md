<div align="center">
  <img src="client/assets/app.svg" alt="PaperShot" width="72" height="72">
  <h1>PaperShot</h1>
  <p><strong>Capture, mark up, hit Enter, paste.</strong></p>
  <p>Native screenshots, recording, and markup for macOS, Windows, and early Ubuntu, with optional self-hosted links.</p>
  <p>
    <a href="#install">Install</a> ·
    <a href="#features">Features</a> ·
    <a href="#privacy">Privacy</a> ·
    <a href="#self-hosting">Self-hosting</a> ·
    <a href="#build">Build</a>
  </p>
</div>

![The editor after a capture](docs/images/editor-dark.png)

- **Plain Rust, no Electron.** Under 6 MB — you forget it is running until you press the shortcut.
- **Shot to chat, no detours.** Drag, point at what matters or hide a secret, hit Enter, paste.
- **Offline by default.** No account; nothing leaves your computer unless you upload.
- **A server that costs nothing to keep.** One container, 7 MB of memory, SQLite and plain files — fits beside anything you already run.

## Install

From [Releases](https://github.com/zudl/PaperShot/releases):

- **macOS 15+** — `PaperShot-…-macos-universal.zip` (unzip, drop in Applications).
- **Windows 10+, x64** — `PaperShot-…-windows-x64-setup.zip` (unzip, run Setup; no admin rights).
- **Ubuntu, Kubuntu 26.04+** — `PaperShot-…-linux-amd64.deb` (`arm64` for ARM), `sudo apt install ./PaperShot-….deb`.

Builds are unsigned by Apple and Microsoft, so your OS warns on first launch.

<details>
<summary>First-launch steps, permissions, and caveats</summary>

- **macOS:** open the app; when blocked, click **Done** (not **Move to Trash**), then **System Settings → Privacy & Security → Open Anyway**. Grant Screen Recording on first capture.
- **Windows:** build 19041 or later. Choose **More info → Run anyway** in Setup. Windows 11 Smart App Control blocks unsigned apps with no override. Uninstalling keeps captures, settings, and sign-in. Mixed-scale monitors are lightly tested.
- **Linux:** early, tested on virtual desktops only.
- **After launch:** no window opens; look in your menu bar or tray. Starts at login (**Settings → General** turns that off). Press `⌥⌘5` (`Ctrl+Alt+5` on Windows/Linux) and drag for your first shot.

</details>

## Features

- **Capture** an area, a window with its shadow, or the screen.
- **Mark up** with arrows, shapes, text, steps, crop, and redaction — editable, drags into any app, with **Trash** in the Editor.
- **Record** an area as MP4 or GIF with optional sound, then trim without touching the original.
- **Library** holds **Local** and **Cloud** captures; shots and marks stay saved on their own, and **Save As…** exports anywhere you choose.

![Recording player and trim slider](docs/images/recording.png)

<details>
<summary>Tools, retention, and Linux gaps</summary>

- **Tools and capture:** window capture keeps shadow and transparency; every shortcut is rebindable. Markup includes arrows, shapes, pen, text, highlighter, numbered steps, crop, blur, mosaic, and solid redaction, plus the **Drag me** tab. Recording captures system sound and mic. **Library** has filters and cleanup.
- **Local retention:** local copies stay 180 days by default, then move to Trash (or are erased if safely in **Cloud**) unless marked **Protect from Cleanup**.
- **Not on Linux yet:** single-window capture (clicking takes the screen), highlighted clicks, and self-updates (new `.deb` is downloaded and verified; you install it). Whole-screen recording has no **Stop** button: use the tray icon or `Ctrl+Alt+9`.

</details>

## Privacy

- The clipboard gets the shot before you redact; press Enter after redacting to replace it.
- Redacted exports strip everything underneath, while the **Library** keeps the original on your computer.
- Uploads happen only on demand; anyone with a link can open it unless your server [requires sign-in](server/.env.example).

<details>
<summary>Redaction, expiry, and network traffic</summary>

- **Before copying:** `Esc` leaves the original on the clipboard. To mark up before copying, use **Annotate on Screen** (`⌥⌘8`, `Ctrl+Alt+8`).
- **Uploads and links:** later edits never change what is online. Links expire after 30 days by default.
- **Network:** capture and markup work offline, no account needed. Releases check GitHub for a signed update at launch, at most once in 5 minutes, and daily. They fall back to your server and download the update. **Settings → General** turns automatic checks off. Connected to a server, the app fetches your list when opening **Library**, checks daily for reserve addresses, and sends OS and app version until you disconnect.

</details>

## Self-hosting

One `docker compose up -d` gives you resumable uploads, expiring links, a web library, space limits, a **Devices** page for downloads, and Google or OpenID Connect sign-in for your domains or addresses. One folder of SQLite and plain files — no database server, no Redis, no queue — fits beside whatever you already run, for free.

[Try it locally in five minutes, then put it online](docs/server.md#deploy). Enter the address in **Settings → Advanced**.

## Build

With [rustup](https://rustup.rs/): `cargo run -p papershot-mac` or `cargo run -p papershot-win` in `client/`. Setup, Linux, server, and tests: [BUILDING.md](BUILDING.md). Own name, icon, and server: [branded builds](docs/branding.md).

## Contributing

[Issues](https://github.com/zudl/PaperShot/issues) and pull requests welcome: [CONTRIBUTING.md](CONTRIBUTING.md). Security: [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). Packages carry notices for included libraries.
