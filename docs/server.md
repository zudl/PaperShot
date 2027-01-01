# Server

## Rules

| Topic | Rule |
|---|---|
| SQLite | One connection behind a mutex, never held during file IO, `synchronous=FULL` |
| Migrations | `server/migrations/<n>.sql`, `user_version`; a newer database stops the start. |
| Blocking work | `App::run` keeps the item's lock through disconnect |
| Log | stdout, route templates, never share links |
## Device API

`GET /api/server`, the rest under `/api/1`, bearer device token. Times: UTC epoch milliseconds. Sizes: bytes. Consumer: `client/core/src/upload/`. `PaperShot-App: macos 1.2.3` goes with every token.

| Call | Behaviour |
|---|---|
| `GET /api/server?address=&nonce=` | no sign-in → `{api: {min, max}, name, maxFileBytes, maxExpiryDays, key, proof?}`, to a device token also `addresses`: Addresses. An app goes on if its number is within `api` |
| `POST /media {fileName, contentType, sizeBytes, expiresInDays?, capturedAt?}` | → `{publicId, chunkBytes}`; id: Public; name nonblank, ≤ 255 characters; `image/png`, `image/gif`, `video/mp4` only: HTML or SVG would run on the origin of the session; more days than the maximum: the maximum; `capturedAt` absent, ≤ 0 or in the future: now |
| `GET /media/{id}` | → `{offset}` = bytes received, `sizeBytes` once published |
| `PUT /media/{id}/content?offset=N` | raw body ≤ `min(chunkBytes, sizeBytes - N)` → `{offset}`; bytes before a failure count |
| `PUT /media/{id}/poster` | 204; optional preview, before complete, `video/mp4` only: whole JPEG or PNG ≤ 1280×720, 4 MiB |
| `POST /media/{id}/complete {sha256}` | → `{url, expiresAt}`; can be repeated with the same hash |
| `DELETE /media/{id}` | 204; own, any state |
| `GET /media?before=&limit=` | own, live, whole, by `createdAt`, newest first → `{serverNow, items: [{publicId, url, fileName, contentType, sizeBytes, sha256, createdAt, capturedAt, updatedAt, expiresAt}], next?, space?}`; `limit` ≤ 200 (default); `next`: a string for `before`, without a meaning; `space`: first page only |
| `GET /media/{id}/thumb` | JPEG ≤ 512 px; 404: video without poster, interlaced, > 100 megapixels |
| `GET /media/{id}/content` | the published file, one range |
| `POST /token {code, codeVerifier, device?}` | → `{token, accountId, email}`: Sign-in; `accountId`: random, never changes |
| `DELETE /device` | 204; the token and its device end |

Every error: `{status, errorCode, errorMessage}`. Apps act on the code. JSON and forms ≤ 64 KiB. New fields and codes can come at any time.

| Status | `errorCode` |
|---|---|
| 400 | `invalid_request`; `unsupported_version`: `/api/<another number>/` |
| 401 | `unauthorized`: token or connect code |
| 404 | `not_found`: unknown, foreign, expired, no such call |
| 405 | `wrong_method` |
| 408 | `timed_out`: no bytes for 30 s |
| 409 | `wrong_offset`, `already_published` |
| 412 | at complete: `incomplete`, `hash_mismatch`, `wrong_type` |
| 413 | `too_large` |
| 507 | `disk_full`: reserve or full; `space_limit`, with `space`: Space |
| 500 | `internal`: only the log says why |

## Sign-in

- OpenID Connect code flow with PKCE. The ID token must include `email_verified = true`.
- `account` (files, limit), `sign_in` (issuer + `sub`, email): an unknown pair makes both. Never joined by an equal email.
- A session or device belongs to one way: its email decides on access and is shown. Admin shows the latest.
- No page adds a second sign-in method yet.
- Google domain entries require matching `hd`, email entries do not.
- Sessions 30 days, devices 90. Every request rechecks the lists; files stay.
- App: `/connect?port=&state=&challenge=&device=` → consent → `http://127.0.0.1:<port>/?code=&state=` → `POST /token`. Code: one use, 60 s, in memory; survives a wrong verifier, dies with its browser session.
- `device` at `/token`: the computer's name, ≤ 64 characters, in no address or log. «This computer»: connected in this session.
- Web forms: `Origin` must equal the address of the request.

## Administrators

- `PAPERSHOT_ADMINS`: addresses, checked at every request, not in the database.
- `POST /admin/find`: part of an address, or a whole own link → owner, size, dates, deletion by row number. The link enters no page, address or log; the owner is not told.
- Refused sign-ins: address, reason, last 20 of a day, in memory, never logged.
- Others: 404.
- Never shown: pictures, names, links, secrets.

## Addresses

- `PAPERSHOT_BASE_URL`, then `PAPERSHOT_RESERVE_URLS`: one server. Address of a request = its `Host` if listed, else the main one: nginx: `proxy_set_header Host $host`.
- Sign-in, forms and cookies stay on it; each needs its `/auth/callback` at the provider. Links too, unless `PAPERSHOT_LINK_URL`.
- `<data>/server.key` (Ed25519, 0600), its public half `key`: the identity of the server, to which the apps bind sign-in, links and list. Made once, never changed; in every backup; lost = a new server for every app.
- `proof` = minisign signature of `papershot-server\n<nonce>\n<address>`, with a device token also `\n<address>` for each of the list; only for a listed address.
- Who blocks must not learn the list: only devices get it, from a listed address, one certificate per domain (public logs), no public page naming several.
- Remove a domain from the list before it lapses.

## Public

- Id: 8 random letters and digits, unique ignoring case (ids name files); older (22) stay valid. The only protection.
- `/m/{id}`: viewer, `no-store`, `og:image`: the picture or poster. `/f/{id}`: file, one range, `Last-Modified`, `private, no-cache`, `?download`. `/f/{id}/poster`: same access.
- `/updates/{file}`: the folder of the app, open to all. Names of `A-Za-z0-9._-` ending `.zip`, `.exe`, `.deb`, `.json`, `.json.minisig`, else 404. Manifests `no-store`, the rest one hour.
- Unfinished, expired, deleted, unknown, cut or missing files: one HTML 404. Missing or cut published files log an `ERROR`, including in both libraries.

## Library

- `?only=screenshots|videos|gifs&sort=updated|size&before=`; invalid cursor: first page.
- Sort: `captured_at` by default, `uploaded_at` (fixed at publication) for `updated`, `size_bytes` for `size`. API: `created_at`.
- `/library/changes?seen=` waits ≤ 25 s for uploads, deletions, expiry changes or ended links. Visible tabs merge updates.
- The selection bar and the owner's viewer confirm permanent deletion via trash, Delete or ⌫ (Mac).
- `theme.js` sets the theme before paint.

## Space

- Per person: `PAPERSHOT_SPACE_LIMIT_GB` (default 1); `account.space_limit_bytes`, set in Admin, wins. 0 = none. Lowered: nothing is deleted.
- Counted: all unexpired and unfinished, under the lock of the insert. `space: {usedBytes, limitBytes}`; `limitBytes` null = none.
- An unfinished upload holds its place until deleted or an hour without a byte.

## Storage

- `<data>/papershot.db`, `<data>/media/<2 characters>/<id>`, `.part` while uploading, `.poster` beside a video, `.thumb` once asked for.
- Complete: verify → fsync file → rename → fsync directories → `uploaded_at`. Stopped before: the upload starts again.
- Delete: `expires_at = 0` → unlink → fsync directory → delete row. Stopped: the sweep goes on.
- Swept every minute: expired, abandoned.

## Deploy

First, locally:

```sh
git clone https://github.com/zudl/PaperShot.git && cd PaperShot/server
printf '%s\n' PAPERSHOT_BASE_URL=http://localhost:9023 PAPERSHOT_DEV_SIGN_IN=on >.env
mkdir -m 700 Data  # Linux: sudo chown 1000:1000 Data
docker compose up -d
curl --retry 9 --retry-all-errors http://localhost:9023/health  # Ok
```

Open `http://localhost:9023`; in the app: Settings → Advanced.

For others: `docker compose down`, empty `Data`, `.env` from `.env.example`, [HTTPS](#https), up again.

Update: `docker compose pull && docker compose up -d`. `PAPERSHOT_IMAGE` pins the image (amd64, arm64).

Without Docker: export the settings and `PAPERSHOT_DATA` (`.env` is not read); it listens on all interfaces.

### HTTPS

`PAPERSHOT_BASE_URL`: the public HTTPS address. Caddy gets the certificate once DNS points here, ports 80, 443 open.

```caddyfile
shots.example.com {
    reverse_proxy 127.0.0.1:9023
}
```

Allow 16 MiB bodies. nginx: no request or response buffering. Access logs contain private links.

nginx brake on guessing, per peer (Cloudflare: its edge); never `X-Forwarded-For`.

```nginx
limit_req_zone $realip_remote_addr zone=papershot_links:1m rate=50r/s;
location ~ ^/[mf]/ {
    limit_req zone=papershot_links burst=500 nodelay;
    limit_req_status 429;
    limit_req_log_level info; # links are secret
    # proxy_* as in /
}
```

### The app

`./Client` beside `compose.yml` (`PAPERSHOT_CLIENT_DIR`), read-only for the server, readable by all: presets, release files as GitHub's reserve. Outside `Data`: a hacked server cannot swap the installer.

Devices offers the highest `x.y.z` of `*-macos-universal.zip`, `*-windows-x64-setup.zip`, `*-linux-{amd64,arm64}.deb`, `-preset-` first, naming missing ones.

### Data

`./Data` beside `compose.yml` (`PAPERSHOT_DATA_DIR`): mode 0700, owned by the server's user (`PAPERSHOT_USER`, 1000:1000), else the start fails, naming the `chown`.

Back up `Data`.

```sh
(
    sudo mkdir -p -m 700 Backup && sudo chmod 700 Backup &&
        docker compose stop server || exit
    status=0
    sudo rsync -a --delete Data/ Backup/ || { status=$?; echo "Backup failed." >&2; }
    docker compose start server && exit "$status"
)
```

Restore into empty `Data`, preserving ownership. Deleted links and disconnected devices can return. Sign everybody out.
