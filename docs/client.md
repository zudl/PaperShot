# Client

## Crates

| Crate (`client/<dir>`) | Forbidden |
|---|---|
| `core` (`papershot-core`): state, rules, painting | OS calls, `cfg(target_os)` |
| `mac` (`papershot-mac`), `win` (`papershot-win`), `linux` (`docs/linux.md`): what the OS does | product logic |

- `Canvas` on CoreGraphics/Direct2D. Even-odd, round caps and joins, y down. `Image`: sRGB BGRA8 premultiplied, tight rows.
- `Surface`: state, `paint`, `event` → effects. Only the state in `core` calls the shell, through `Shell` traits, one type per system (`settings` apart).
- Redaction: colours only from pixels at redacted areas' edges, never under them or outside crop; none left: solid. `Source::clean` replaces pixels before any scaling, for screen and export.
- `Document::canvas` grows around marks more than half a stroke outside crop or capture, 8 pt margin. `fit_canvas` shares undo step, never on a live selection. White padding unless capture is transparent. Cropped pixels stay hidden. Area limit: larger of 60 MP and twice the base. Redactions and spotlights never widen it.
- `Document::paint`: screen only.
- macOS windows paint on CPU (GPU: 230 MB); `Surface::plates` without a canvas.
- `tools::Annotator`: `document()` includes unfinished text; `escape` `None`: may close.
- Windows: DXGI flip-model swap chains (`ID2D1HwndRenderTarget` can stay blank, `DXGI_STATUS_OCCLUDED`). `WM_CLOSE` asks `Surface::close`; `Host::close` bypasses it.
- Windows menus, dialogs follow `AppsUseLightTheme`. Popups clear hover.
- ScreenCaptureKit callbacks never wait for another (deadlock).
- `swift client/mac/scripts/icons.swift` makes `.icns`, `client/win/icons.res`.
- Tray menu's row (`Captures::glance`): local bytes, counted by writer per changed item, hidden until known; cloud: last read, uploads, deletions; opens Library. Icon: recording, update ready, idle.

## Overlay

- `core/overlay::Overlay`: selection on frozen frame of 1 monitor; `core/overlay::Selection`: all of them, closing together. Click: < 3 pt, targets front window under pointer, none: monitor.
- Window click: macOS ScreenCaptureKit, desktop-independent, shadow, alpha, density from largest display overlap. Windows `capture/window`: WGC, owned windows, own shadow. Fallback (including HDR on Windows): frozen crop. Previous area: window frame. Annotation, recording: screen areas. PNG keeps alpha, TIFF: white. Redaction skips alpha-zero samples.
- macOS drag: other monitors stay shaded.
- Main thread hung 10 s: abort. Dialogs: `app::present`, after selection.
- Windows draws textures on their capture device, caches `GraphicsCaptureItem` until `WM_DISPLAYCHANGE`; windows share one D3D device.

## Annotating, Editor

- Screenshots open from memory, focused; earlier keys dropped. Next capture replaces an untouched, self-opened one.
- With `ToolSettings` a chosen area is annotated (`Command::Annotating`: other monitors rest), its handles work under every tool. An output ends it: `Command::Finish`, area pixels. `Esc` ends text, crop, selection, then discards.
- One Editor per item. Stored 1 s after an edit (within 5 s; unfinished gestures, text wait), on output, focus loss, closing (hidden until written, back on failure). Green check: written. Enter returns focus after filling clipboard. Drag waits for edits, hides window, closes on drop.
- `Meta::name`: typed in title, given to snapshots, native title; the file here, links keep theirs. Outputs take name shown at their press (`Label`); not stored: no output. Older apps drop it.
- Edited pixels: `history/writer::draw`; unchanged: reused.
- A drawn crop applies on release. In the Editor a handle change waits for Crop, Enter, another tool, output, drag, close; Esc, undo drop it.
- Output: at most 60 MP, 16384 a side (or the picture's own). Its lock closes with sizes.
- `Stretch`: in other proportions marks follow points; text, widths take lesser scale.
- `Event::Scroll::notches`: a wheel: macOS without phases, Windows by input source, unknown: whole 120s. Else fingers.
- One colour, width, opacity for every tool, also when changed on a mark; highlighter: width × 6 (`Tool::unit`). Never stored: the tool; an Editor continues its overlay's (`Drawn`). No opacity for redactions and spotlights. Marks fade as one `Canvas` group.
- `core/slip`: progress fills Upload button, then a strip tells result. «Copied» only while clipboard is at its receipt, compared (`Command::CheckLink`) at first sight, on focus and hover; else Copy (`copy_link`: link shown, never an upload). A copied link leaves after 5 s, unless hovered. An edit, closing `Esc` send it back. Over a player: `Command::Cover`, shell cuts it out.
- `Effect::Animate`: one `Event::Frame`; display clock runs between. Hidden: `Duration::MAX`.
- `ToolSettings::merge`: only what a surface changed. A rebind reaches open Editors.
- Widths: points, in a document pixels (`Annotator::density`).

## Capture

- macOS: one `SCScreenshotManager` frame per display. Own windows show, except a running recording's bar and outline.
- Optimize for Retina (macOS, on): output starts in points, areas use whole points, `original.png` is native. macOS Editor fits in points.
- Windows: one WGC frame per monitor; HDR scRGB float/SDR white, clamped, to sRGB. Bar and outline: display affinity.

## Recording

- `Encoding`, on every system: rate is only a ceiling, a quantizer floor ends refinement, whole pictures after 10 s.
- `meta.json` last. On stop, or at start after a kill, `file::whole`: both sounds in one track (players take only first), index first. Failed: kept for next start. Empty: deleted.
- macOS: source timeline, else clock; last frame repeated, missing sound silent up to 1 s behind (the encoder ignores gaps). A microphone without samples for 3 s ends recording.
- `file::Feed` never blocks; full: ends with a message. After end: nothing admitted, queued samples dropped (privacy). System sound: one layout, `AVAssetWriter` fails on a change. One recording until its file is in history; clipboard claimed at Stop, not emptied (`Claim::later`); tray «Saving…».
- Stream error, full disk, display gone, sleep: file kept, reason shown. Quit finishes it, exports too.
- No capture before Record. Windows: one opaque window per control (swap chains lack transparency), layered shade and border.
- Starts once setup windows, menus are gone. Frames are held under a pressed Stop, tray menu, confirmation; Stop counts from there.
- Windows `recorder::record`: one monitor, physical desktop pixels, new file. WGC, D3D11 crop/scale/NV12,
  MF H.264 (narrow range; matrix by height, as players guess: no tag reaches file), fixed-rate repeats on idle, 2 s fragments. Stop remuxes with `moov` first;
  sample readback failure preserves fragments. WASAPI mixes initial default render endpoint and selected mic to
  QPC-aligned stereo 48 kHz AAC; no output, or lost midway: told once, goes on. GIF uses shared writer.
- Handles snap to sample boundaries, exclusive end. Exported 1 s after a change, on outputs, tab, closing, one by one; a change, Delete stop one no output waits for (`trim::Stop`). `Press`: its sign-in, clipboard. Uncut: the original.
- Trim of an MP4: samples as they are at a sync start, else encoded again (no hidden frame stays), as Balanced; index first. ~40 ms of sound outside cut may stay. GIF: whole frames and delays, first kept frame composited.
- Windows player: `IMFMediaEngine` in a disabled child window, shown at its first frame; without a sound output only muted, else no picture.

## Clipboard, drag

- Copy: PNG, bitmap. macOS: `Document::density` × 72 dpi, `host::Claim`: empty on acceptance, fill on completion unless superseded. Windows: `exchange::Claim`, same; `CF_DIBV5` and 96 dpi PNG: Paint keeps dimensions at any scale. A recording: file reference only.
- By captures, Copy, never edits, trims. A requested link replaces copy at its count. Deleting its capture empties it.
- Drag: history file as one item carrying file URL (`CF_HDROP` on Windows), PNG, bitmap; no promises. Failed copy: `CopyFailed`, rest of batch dropped.

## Library

- Top row: filters, or acts that work. On focus: reread if stale.
- `window::Sort`: not remembered. Created: `Meta::captured`. Updated: `Item::updated`, the last edit, never an upload. Only in Cloud: the server's dates, else `createdAt`.
- Copy claims at gesture; one screenshot: image, else files.
- Drag: local files, foot counts the rest; waits for unwritten. A press keeps its card when list changes.
- Show in Finder: saved files, else a snapshot, never the only file.
- Delete, retention: the item goes to Trash (Recycle Bin asks before what it does not take), saved files stay; refused: links stay, retention tries again; put back: `History::look_again`. Refused during its Save As. Delete asks for several, links, unsaved edits, uploads, trims. In Editor, Trim: links, late uploads too; asks unless window came with the capture. `Meta::keep` (bookmark): no retention.
- `core/cloud::List`: the account's live files, whole or none: on opening, focus (30 s apart), after uploads, deletions. No answer: last one, its age. Another account: list, small pictures deleted. Video without one: from its file, once opened.
- `History::sync`: the server decides over links known before the reading: dates, addresses taken, missing forgotten. A card: item, or row without one.
- Uploads only by Upload. One press: links copied at its end unless clipboard changed. `current_links`: only live ones of revisions shown. Links end by the server's clock (`List::time`).
- Download: `cloud/<id>-new.*`, size, SHA-256 checked, then `History::bring`, with its link if still listed: new id, so retention begins; the server's dates, `updatedAt` until an edit (`uploadedAt`: creation).
- Local copy erased permanently (`history::remove`): the account's newest list, read now, has the file's SHA-256 > 7 more days; chosen revision; no edits but smaller output, no cut, `original.kept`. Else Trash. Cleanup reads for itself; retention erases only with a reading. Protected, used: stays.
- Links go only by Delete Local and Cloud, Delete Link(s), on their own thread; 404: deleted. Failure: Try Again. Of another account: stay.

## Local data

`~/Library/Application Support/<folder>`, `%LOCALAPPDATA%\<folder>`; `<folder>`: `brand::FOLDER`, one process each: macOS `lock`, Windows mutex.

```
settings.json                              `settings::Settings`
reserve.json                               `upload::ways::Known`
history/<id>/<time>.png|mp4|gif            screenshot output or original recording
history/<id>/<rev>/<name>.png|mp4|gif      snapshot hard link (`Item::snapshot`; of a trim in `<rev>-shared`) or trim export
history/<id>/original.png                  pre-edit screenshot, local only
history/<id>/meta.json                     `history::Meta` (fixture in `client/core/testdata/meta.json`)
history/<id>/export.json                   `saved::Export`, of the last Save As…
cloud/list.json, cloud/<id>.jpg            `cloud::List`, small pictures
```

- `<id>`: epoch ms, only the folder's name. First capture: clipboard, media file, then `meta.json`; a download: `meta.json` first.
- Atomic renames in order: `meta.json` with new `rev`, output, `outputRev`. At start `rev != outputRev` is rendered first. Annotated first save: `original.png` before metadata. An original alone is deleted.
- Save As… (`Captures::save`, `core/saved`): the system's dialog, one at a time, after a selection; several: one folder. Off main: snapshot at press, temporary file, rename. Replaced only what the dialog asked about. Else the name is claimed (`create_new`); taken: told, several: numbered. Quit: refused only while writing. Under it hotkeys only end a recording.
- Trim: exported, synced off the writer with a `Hold`; it clears an unpublished revision, moves the file in, selects it by one rename of `meta.json`, deletes the cut before. Reset: the original, new revision.
- Only `core/history/writer` changes the rest, upload metadata too. Windows PNGs carry no scale.
- `format` in `meta.json`, `settings.json`: raised when an older app would lose more than `name`. Higher: capture shown, copied, never opened, written, expired; settings read only, told once. Other files: caches, unreadable: empty.
- Start: index loaded, temp files swept; item without a readable `meta.json` is rebuilt from its output (MP4 and GIF finished first; it, `original.png` → `*.kept`, never shown: redactions lost), `rev` above all its folders; a trimmed recording: left hidden. Retention runs at start, on change, at captures; skips a `history::Hold`.

## Settings

- `core/settings::State` owns the file, atomically. Bad fields spoil no other; `tools` is one. retentionDays: absent 180, invalid or settings unreadable 365.
- Last Save As… folder: remembered by macOS, Windows; first Pictures, or Movies/Videos (GIF too).
- Start at login: once for new installations (no data folder) in Applications, Programs or `/usr`; elsewhere `loginDue` waits.
- Windows: `TaskDialogIndirect` needs common controls 6 manifests. Prompts pause hotkeys and tray. Session end saves; uploads block it.
- Account: token, `accountId`, email (only shown) by server key in `sign-in.json` (0600, macOS: no backups), Windows a generic credential (`<folder>:<key>`); Disconnect deletes it.

## Upload

- Server precedence: `PAPERSHOT_BASE_URL`, Settings, built-in. `brand::PRESET` is written into empty settings: updates lack it. Invalid server settings: no fallback. Saved after `GET /server`. Links, list, sign-in bound to `serverKey`, proven for the address (`ways::identify`), and `accountId`. Sign-in uses IPv4 loopback (`docs/server.md`).
- Without a server the first upload opens Advanced, waits (`needs_server`) for check, sign-in; Cancel, timeout, closing Settings drop it. HTTP 401 clears the session, offers Connect in the window (`captures::Place`: Editor or Trim). Later sign-ins retry nothing.
- `upload/ways.rs`: other addresses of the same server, from it (daily, with the token), the user (Advanced, `settings.json`). Twice no answer, a foreign one, or < 64 KiB of a chunk → all others asked at once; one with a valid `proof` (`docs/server.md`) used until the main one is back (asked at launch and hourly before an upload); none has one: the upload ends. Each proves itself before a token, the main one once per run (`Ways::ready`).
- No room (`space_limit`): nothing sent, a question tells what helps.
- Video poster: first picture, after the bytes within 5 s; failures ignored.
- `capturedAt`: `Meta::captured`. One worker, one snapshot at a time; dropped connections resume at the server offset, three times without progress.
- An edit cancels work for the old revision at once, a cut at its release. Pending: dropped. Active: stops at a request boundary, one DELETE; the same revision waits. Published before: kept, no link, told. An account change stops uploads asked for before. Quit asks while uploads, link deletions outstanding; refused while a trim is saved.
- Unsaved failure after complete was sent: one DELETE with the job's own token; failed: `MayBeOnline`, told.
- After complete, the writer checks `rev == outputRev == Upload.outputRev` and saves the upload before the link is issued. Delivery checks only for a draft (moved Trim handles); an accepted offer asks the history again. An upload after editing creates a new link.

## Updates

Release checks require compiled-in feed and key.

- `update-{macos,windows,linux,linux-arm64}.json`, `.minisig`, zip (universal), `.exe`, `.deb`. Checked: signature, edition (id), system, architecture, higher version, size, SHA-256.
- Launch unless attempted within 5 min (`<data>/update-attempt`, epoch ms). At 60 s unless answered, then daily, hourly until answered. Manual anytime.
- Fallback: `/updates` at every current server address. First loop wake clears `<data>/update`, including the previous copy. Replacements stage in `new`.
- Settings: one button, the next act (`Updates::step`).
- `Captures::busy` greys the line. Windows close as at Quit. The new copy (`--replace <old> <seals>`) waits for stdin EOF from the old process, checks its own seal (code directory hash or SHA-256), then the installed copy's, exchanges once and starts.
- `System::replaceable` (another volume than the data, not only this user's, Windows: outside their profile) or `accepts` refuses, or an exchange failed (`--not-updated`): shown, not replaced.
- Tests: `client/mac/l2/update.sh`, `client/win/l2/update.sh`.
