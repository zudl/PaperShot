# Building

## What you need

| | macOS | Windows | Linux |
|---|---|---|---|
| System | 15 or later | 10 (19041) or later, x64 | Docker, on any |
| Compiler | [rustup](https://rustup.rs/) | [rustup](https://rustup.rs/) | in the image |
| Linker | `xcode-select --install` | [Build Tools for Visual Studio](https://visualstudio.microsoft.com/downloads/), "Desktop development with C++" | in the image |
| Scripts | | Git Bash, part of [Git for Windows](https://gitforwindows.org/) | |
| Installer | | [Inno Setup 6](https://jrsoftware.org/isdl.php) | |

Use rustup with `~/.cargo/bin` first in `PATH`. Homebrew cargo ignores `rust-toolchain.toml`.

## The app

From the repository root, on Windows in Git Bash:

```bash
scripts/third-party.py    # Python 3 and curl: the notices of the libraries, which every package carries
client/scripts/package.sh
```

The zip is in `client/target/dist/`. On a Mac `--universal` builds for both processors. Linux packages, x64 and ARM: `client/linux/l2/run.sh package`. Signing, name, icon and server: [docs/branding.md](docs/branding.md).

## The server

```bash
scripts/third-party.py
cp LICENSE THIRD_PARTY.md server/
docker build -t server:local server
```

Start it as in [docs/server.md](docs/server.md#deploy), with `PAPERSHOT_IMAGE=server:local` in `.env`. Without Docker: `cargo build --release` in `server/`.

## Checks

```bash
scripts/gate.sh client server
```

Checks docs, formatting, lints and tests. macOS also lints the Windows app and, with Docker, checks the Linux app.

`client/mac/l2/run.sh --build` and `client/win/l2/run.sh` take over mouse and keyboard. On macOS, grant Accessibility to the driver and Screen Recording to the signed release app that `--build` replaces in the main checkout.

`client/linux/l2/run.sh gnome|kde <command>` runs it on an Ubuntu desktop in Docker.
