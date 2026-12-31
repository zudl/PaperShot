# A build with your server

Without one colleagues install a [release](https://github.com/zudl/PaperShot/releases) and type your address once. Built in, nobody types it.

| | Preset | Own brand |
|---|---|---|
| What | the ordinary app, knows your server | your name, icon, id; beside the ordinary one |
| `branding.env` | no `BRAND_NAME`, no `BRAND_ID` | both |
| Updates | the common ones, your server stays | [yours](#update), you build each version |
| on macOS | the first by hand: another certificate, Screen Recording is asked once more | by itself with your certificate |

A preset is handed out once and needs only `BRAND_SERVER` and [signing](#signing).

## What you need

- Each system builds its own app.
- The tools from [BUILDING.md](../BUILDING.md) and [gh](https://cli.github.com/), after `gh auth login`.
- The sources of a release, on each machine (replace `0.1.0`):

```bash
gh release verify v0.1.0 --repo zudl/PaperShot &&
    git clone --branch v0.1.0 https://github.com/zudl/PaperShot.git papershot-0.1.0 &&
    git -C papershot-0.1.0 rev-parse HEAD
```

The last line must be the commit of the first. Keep settings and keys outside the repository.

- A running [server](#the-server).

## Settings

```bash
mkdir -p ~/shot-keys
cp client/branding.example.env ~/shot-keys/branding.env
export BRANDING=~/shot-keys/branding.env
```

## Build

On each system, from the repository root (Git Bash on Windows):

```bash
scripts/third-party.py    # Python 3 and curl
client/scripts/package.sh
```

For a universal Mac build add `--universal` (automatic with updates).

Check the printed server and id. On Windows it is `…-setup.zip`, an installer for the current user. It replaces an installation of `BRAND_ID`, asks a running app to save and quit, keeps all data.

## Signing

Unsigned builds can trigger warnings. Ad hoc macOS builds lose Screen Recording on update and are replaced by hand.

**macOS, a certificate of your own (free).** Keychain Access → Certificate Assistant → Create a Certificate, type *Code Signing*. Then:

```
BRAND_MAC_IDENTITY=Acme Code Signing
```

The warning at the first start stays, the permission survives updates. One certificate for every version, with a backup: a new one asks everybody again. Another keychain: set `BRAND_MAC_KEYCHAIN` and `BRAND_MAC_KEYCHAIN_PASSWORD_FILE`.

**macOS, Developer ID (Apple Developer Program, paid).** Set `BRAND_MAC_IDENTITY=Developer ID Application: …`, build, submit the printed zip:

```bash
xcrun notarytool submit "path/to/archive.zip" --keychain-profile "profile" --wait
```

After approval, unpack the zip and run `xcrun stapler staple "Acme Shot.app"` in the extracted folder. Pack that folder again, for people and updates:

```bash
bash -c '. client/scripts/brand.sh && brand_mac_zip "$1" "$2" && brand_feed macos "$2"' - "path/to/folder" "path/to/archive.zip"
```

**Windows.** Install the certificate for the current user and set `BRAND_WINDOWS_CERTIFICATE` to its SHA-1 thumbprint, `BRAND_WINDOWS_TIMESTAMP` to the timestamp address of the issuer: without it the signature ends with the certificate. `signtool` comes with the Windows SDK.

## Hand it out

With the zips on [your server](#the-server) everybody who signs in there finds them. The steps are [those of the ordinary app](../README.md#install), without the address.

## Update

Own brand: build the new version with the same id and certificate. Colleagues quit, replace and restart the app, or use automatic updates.

**By itself.** The app looks into a folder of yours daily, without an answer into `/updates` of its server. Set it up before the first hand-out; macOS needs a [certificate](#signing).

Once, on the Mac that signs, with [minisign](https://jedisct1.github.io/minisign/):

```bash
minisign -G -E -p ~/shot-keys/shot.pub -s ~/shot-keys/shot.key
```

```
BRAND_UPDATES=https://shots.example.com/updates
BRAND_UPDATE_KEY=<second line of shot.pub>
```

Back up `shot.key` and password: without them everybody installs by hand again.

Each version:

1. `client/scripts/package.sh` on both systems fills `client/target/dist/feed/`.
2. Copy the `*-windows-*` files from there into that folder on the Mac. Without them the update is for macOS alone.
3. `client/scripts/sign-feed.sh client/target/dist/feed ~/shot-keys/shot.key`. It refuses other bytes under a published version: raise it.
4. Copy it into `Client` beside the server's `compose.yml`, the manifests last. Earlier files stay.

```bash
to=host:papershot/Client/
rsync -rt --chmod=D755,F644 --exclude '*.build' --exclude 'update-*' client/target/dist/feed/ $to &&
    rsync -rt --chmod=D755,F644 --exclude '*.build' client/target/dist/feed/ $to
```

## The server

Use the same [server image](server.md#deploy). Set `PAPERSHOT_NAME` in `server/.env` and match `PAPERSHOT_BASE_URL` to `BRAND_SERVER`. Preset or no updates: copy the macOS zip built with `--universal` and the `-setup.zip` from `client/target/dist/` into [`Client`](server.md#the-app) yourself.

"Update Ready…" instead of "Restart to Update": external disk, outside the user's folder (Windows), another certificate (macOS). Replace by hand.
