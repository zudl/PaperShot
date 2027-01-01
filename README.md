# <img src="client/assets/app.svg" alt="" width="32" height="32"> PaperShot

**Screenshots and screen recordings, ready to paste.**

[**Download**](https://github.com/zudl/PaperShot/releases/latest) ([install](#install)) for macOS 15+, Windows 10+ and Ubuntu 26.04+ (early). Under 4 MB, free, works offline, no account.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/images/hero.png">
  <img src="docs/images/hero.gif" width="830" alt="A wrong year is marked, an address blurred, the screenshot dragged into a chat.">
</picture>

Press `⌥⌘5` (`Ctrl+Alt+5` on Windows and Linux) and drag: the area is copied. Mark it up, then `Enter` copies again, or drag the **Drag me** tab into a chat.

## What it does

- **Capture** an area, the whole screen or a window (macOS and Windows).
- **Crop and mark up** with arrows, shapes, text, numbered steps, a pen and a highlighter.
- **Hide** private details with blur, mosaic or a solid block; exports keep no pixels from underneath. `⌥⌘8` (`Ctrl+Alt+8`) hides before anything is copied.
- **Record** an area as MP4, with system sound and a microphone, or as GIF.
- **Share:** `Enter` copies, **Drag me** drags the file, **Save As…** saves it. **Upload** gives a link and needs [your own or your team's server](#your-own-server), with sign-in.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/images/record.png">
  <img src="docs/images/record.gif" width="830" alt="A recording is trimmed and uploaded.">
</picture>

Press `⌥⌘9` (`Ctrl+Alt+9`), drag, click **Record**. Stop, trim both ends, click **Upload**: the link is copied.

<details>
<summary>Shortcuts</summary>

| | macOS | Windows, Linux |
|---|---|---|
| Capture an area | `⌥⌘5` | `Ctrl+Alt+5` |
| Capture the screen | `⌥⌘6` | `Ctrl+Alt+6` |
| Upload an area and copy the link | `⌥⌘7` | `Ctrl+Alt+7` |
| Mark up before copying | `⌥⌘8` | `Ctrl+Alt+8` |
| Record | `⌥⌘9` | `Ctrl+Alt+9` |
| Open the last capture | `⌥⌘0` | `Ctrl+Alt+0` |
| Library | `⇧⌥⌘0` | `Ctrl+Alt+Shift+0`, Linux `Ctrl+Alt+4` |

Change them in **Settings → Hotkeys**; on Wayland, in the system's settings.

</details>

## Reopen a capture

Every capture goes to your **Library**. Edits and trims save themselves.

<img src="docs/images/library.png" width="830" alt="The Library with Local and Cloud captures">

- **Local** captures stay 180 days by default. **Protect from Cleanup** keeps one.
- **Cloud** shows your uploads. The menu begins with the space both use.
- Mac screenshots go out at 1×; the full-resolution original stays here (**Optimize for Retina** in Settings).

## Install

In [Releases](https://github.com/zudl/PaperShot/releases/latest), take the file ending in:

- **macOS 15+:** `macos-universal.zip`. Unzip, move to Applications.
- **Windows 10+, x64:** `windows-x64-setup.zip`. Unzip, run Setup. No admin rights.
- **Ubuntu, Kubuntu 26.04+:** `linux-amd64.deb` or `linux-arm64.deb`. Open it to install.

macOS and Windows may warn or block the launch: the app lacks a developer signature they trust. No window opens: PaperShot sits in the menu bar or tray.

<details>
<summary>First launch, and Windows 11 Smart App Control</summary>

- **macOS:** click **Done** (not **Move to Trash**), then **System Settings → Privacy & Security → Open Anyway**. Allow Screen Recording at first capture.
- **Windows:** needs build 19041 or later. Click **More info → Run anyway**. Smart App Control blocks unsigned apps; no exception.
- PaperShot starts at login; **Settings → General** turns that off.

</details>

<details>
<summary>Known limits</summary>

- **Linux** is early, tested only on GNOME and KDE in Docker. No click highlights. Install updates yourself. Stop a whole-screen recording from the tray or `Ctrl+Alt+9`.
- **Windows:** mixed monitor scales are lightly tested.

</details>

## Privacy

- PaperShot uploads only when you choose **Upload** or its shortcut.
- Anyone with the link can open an upload, unless the server requires sign-in. Links expire after 30 days by default.
- Originals of edited captures stay in the local Library only.

<details>
<summary>What the app sends by itself</summary>

It checks GitHub for signed updates at launch and daily, and downloads them; a blue arrow on the icon shows one ready. **Settings → General** turns that off. Connected to a server, it fetches your uploads list, asks daily for its backup addresses and sends your system and app version.

</details>

## Your own server

One container and one data folder host the web library, expiring links, space limits and Google or OpenID Connect sign-in.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/web-dark.png">
  <img src="docs/images/web-light.png" width="830" alt="The web library">
</picture>

[Set it up](docs/server.md#deploy), then enter the address in **Settings → Advanced**.

## For developers

Open source, written in Rust, no Electron. [Build](BUILDING.md), [brand](docs/branding.md), [contribute](CONTRIBUTING.md), [report a bug](https://github.com/zudl/PaperShot/issues) or a [security problem](SECURITY.md). [MIT licence](LICENSE). [Picture credits](docs/images/CREDITS.md).
