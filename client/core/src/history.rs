use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cloud::{List, Row};
use crate::document::{Document, in_points};
use crate::editor::trim::Range;
use crate::geometry::PixelSize;
use crate::recorder;
use crate::upload::{Save, Upload};

pub mod writer;

/// `history/<id>/meta.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    format: u32,
    /// Epoch ms. Of a download: when it came here. Kept only as the name of the folder.
    #[serde(skip)]
    pub created_at: u64,
    /// Of a download: the date of creation it came with. Older versions know only when the server
    /// got it, hence the key.
    #[serde(
        rename = "uploadedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub captured_at: Option<u64>,
    /// The last edit, of a download until then the one on the server. Older versions drop it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    /// Of the capture before edits.
    pub size: PixelSize,
    #[serde(default)]
    pub document: Document,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub uploads: Vec<Upload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<Range>,
    /// Its time never ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Until `convert`: now the file itself has it.
    #[serde(default, skip_serializing)]
    name: Option<String>,
    #[serde(default, rename = "outputRev", skip_serializing)]
    legacy_output_rev: serde_json::Value,
}

impl Meta {
    pub(crate) fn new(created_at: u64, size: PixelSize) -> Self {
        Self {
            format: FORMAT,
            created_at,
            captured_at: None,
            updated_at: None,
            size,
            document: Document::default(),
            rev: 0,
            uploads: Vec::new(),
            trim: None,
            keep: false,
            name: None,
            legacy_output_rev: serde_json::Value::Null,
        }
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let mut meta: Self = serde_json::from_slice(&fs::read(path)?)?;
        let folder = path.parent().and_then(Path::file_name);
        let id = folder.and_then(|name| name.to_str()?.parse().ok());
        meta.created_at = id.unwrap_or_default();
        Ok(meta)
    }

    /// The earliest date known.
    pub fn captured(&self) -> u64 {
        self.captured_at.unwrap_or(self.created_at)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_atomic(path, &serde_json::to_vec(self)?)
    }
}

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// A link that ends sooner is no copy to rely on.
pub(crate) const SAFE_MS: u64 = 7 * DAY_MS;
/// Of `meta.json`.
const FORMAT: u32 = 1;
const META: &str = "meta.json";
/// What an edited item shows, for other applications.
const SHARED: &str = "shared";
pub(crate) const DELETED: &str = ".deleted-";
/// A render on its way to `SHARED`.
const MADE: &str = ".made.tmp";
const MEDIA: [&str; 3] = ["png", "mp4", "gif"];
const NAME_LETTERS: usize = 80;
/// Linux takes 255, with the extension and what a copy adds.
const NAME_BYTES: usize = 240;

/// `name` as the stem of a file on any system. Empty: nothing is left of it.
pub(crate) fn safe_stem(name: &str) -> String {
    const EDGES: [char; 2] = [' ', '.'];
    // On one of the systems: files travel.
    let forbidden = |letter: char| letter.is_control() || r#"<>:"/\|?*"#.contains(letter);
    let name = name.replace(forbidden, "-");
    let mut bytes = 0;
    let fits = |letter: &char| {
        bytes += letter.len_utf8();
        bytes <= NAME_BYTES
    };
    let letters = name.trim_matches(EDGES).chars().take(NAME_LETTERS);
    let mut stem: String = letters.take_while(fits).collect();
    stem.truncate(stem.trim_end_matches(EDGES).len());
    // `convert` looks for a file of this name.
    if stem.eq_ignore_ascii_case("original") || is_device(&stem) {
        stem = "Capture".into();
    }
    stem
}

/// Windows opens no file of this name, whatever its extension.
fn is_device(stem: &str) -> bool {
    let first = stem.split('.').next().unwrap_or_default();
    let first = first.trim_end().to_ascii_uppercase();
    let numbered = first.strip_prefix("COM").or(first.strip_prefix("LPT"));
    ["CON", "PRN", "AUX", "NUL"].contains(&&*first)
        || numbered.is_some_and(|number| {
            let mut digits = number.chars();
            matches!(digits.next(), Some('1'..='9' | '¹' | '²' | '³')) && digits.next().is_none()
        })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// As it was captured, never written again. Its name is that of the capture.
    pub file: PathBuf,
    pub meta: Meta,
}

impl Item {
    /// The last edit, never an upload; without one the creation.
    pub fn updated(&self) -> u64 {
        self.meta.updated_at.unwrap_or(self.meta.captured())
    }

    /// Without the extension.
    pub fn name(&self) -> String {
        let name = self.file.file_stem().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    /// Of `typed`. Nothing: that of its file.
    pub(crate) fn name_for(&self, typed: &str) -> String {
        let given = safe_stem(typed);
        if given.is_empty() { self.name() } else { given }
    }

    pub(crate) fn kind(&self) -> Cow<'_, str> {
        self.file.extension().unwrap_or_default().to_string_lossy()
    }

    pub(crate) fn directory(&self) -> &Path {
        self.file.parent().unwrap_or(&self.file)
    }

    pub(crate) fn is_edited(&self) -> bool {
        self.meta.trim.is_some() || self.meta.document != Document::default()
    }

    /// The marks or the cut in a file. One that exists is of this revision.
    fn render(&self) -> Option<PathBuf> {
        let name = self.file.file_name()?;
        let file = self.directory().join(SHARED).join(name);
        file.exists().then_some(file)
    }

    /// `None`: it is to be made again, and the original is not for others.
    pub fn shown(&self) -> Option<PathBuf> {
        if self.is_edited() {
            self.render()
        } else {
            Some(self.file.clone())
        }
    }

    /// `shown`, for another application: from now it stays for a day.
    pub(crate) fn hand_out(&self) -> Option<PathBuf> {
        let file = self.shown()?;
        if self.is_edited() {
            // Windows needs a writable handle for it.
            let open = File::options().write(true).open(&file);
            let _ = open.and_then(|file| file.set_modified(SystemTime::now()));
        }
        Some(file)
    }

    pub fn reusable_upload(&self, account: &str, server: &str, now: u64) -> Option<&Upload> {
        self.meta.uploads.iter().rev().find(|upload| {
            upload.account == account
                && upload.server == server
                && upload.output_rev == self.meta.rev
                && upload.expires_at > now
        })
    }

    /// The links of an unedited capture that end after `until`, by the clock of the server: of
    /// another one there is something here that never got there.
    pub(crate) fn online(&self, until: u64) -> impl Iterator<Item = &Upload> {
        let whole = !self.is_edited();
        self.meta.uploads.iter().filter(move |link| {
            whole && link.output_rev == self.meta.rev && link.expires_at > until
        })
    }

    /// Whether the server had the same bytes when `list` was read, and has them for long enough to
    /// need none here.
    fn is_online(&self, list: &List, now: u64) -> bool {
        let until = list.time(now) + SAFE_MS;
        let mut links = self.online(until);
        links.any(|link| {
            let mut rows = list.rows.iter();
            let row = rows.find(|row| row.public_id == link.public_id);
            list.owns(link)
                && row.is_some_and(|row| {
                    row.expires_at > until && hash(&self.file).is_ok_and(|own| own == row.sha256)
                })
        })
    }

    /// Of what it shows, and of what that was made from when that is another file.
    pub fn bytes(&self) -> (u64, u64) {
        let size = |file: &Path| fs::metadata(file).map_or(0, |file| file.len());
        match self.is_edited().then(|| self.render()).flatten() {
            Some(render) => (size(&render), size(&self.file)),
            None => (size(&self.file), 0),
        }
    }

    /// The old render goes first: one left behind could lack a redaction. `made`: in the folder of
    /// the item, synced.
    fn revise(&mut self, meta: Meta, made: Option<&Path>) -> io::Result<()> {
        match fs::remove_dir_all(self.directory().join(SHARED)) {
            Ok(()) => {
                #[cfg(test)]
                tests::written();
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        self.change(meta)?;
        made.map_or(Ok(()), |made| self.publish(made))
    }

    fn publish(&self, made: &Path) -> io::Result<()> {
        let shared = self.directory().join(SHARED);
        fs::create_dir_all(&shared)?;
        put(
            made,
            &shared.join(self.file.file_name().unwrap_or_default()),
        )
    }

    /// Of the metadata alone.
    fn change(&mut self, meta: Meta) -> io::Result<()> {
        meta.save(&self.file.with_file_name(META))?;
        self.meta = meta;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revision {
    pub item: u64,
    pub output: u64,
}

impl From<&Item> for Revision {
    fn from(item: &Item) -> Self {
        Self {
            item: item.meta.created_at,
            output: item.meta.rev,
        }
    }
}

pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_millis() as u64
}

/// Keeps an item from expiring for as long as it exists.
pub type Hold = Arc<()>;

pub struct UploadItem {
    pub item: Item,
    pub hold: Hold,
    /// For other applications and the server.
    pub file: PathBuf,
}

fn hash(file: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(file)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

type Trash = fn(&Path) -> io::Result<()>;
/// Paints a document over the original and returns the contents of the file.
type Render = Box<dyn Fn(&Path, &Document) -> io::Result<Vec<u8>> + Send>;

/// The `history` directory. Only the encode/write worker has one.
pub struct History {
    root: PathBuf,
    retention_days: u16,
    trash: Trash,
    render: Render,
    held: Vec<(u64, Weak<()>)>,
    /// Oldest first.
    items: Vec<Item>,
}

impl History {
    /// Finishes what a killed process left. `recover` makes the file of an interrupted recording
    /// whole and returns its size; `InvalidData`: it has nothing to play, and goes.
    pub fn open(
        root: PathBuf,
        now: u64,
        retention_days: u16,
        trash: Trash,
        render: Render,
        recover: impl Fn(&Path) -> io::Result<PixelSize>,
    ) -> io::Result<Self> {
        fs::create_dir_all(&root)?;
        let mut items = Vec::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let dir = entry.path();
            if !dir.is_dir() || recorder::is_begun(&dir) {
                continue;
            }
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|name| name.strip_prefix(DELETED))
                .is_some_and(|id| id.parse::<u64>().is_ok())
            {
                let _ = fs::remove_dir_all(dir);
            } else if let Ok(Some(item)) = convert(&dir).and_then(|()| load(&dir, &recover)) {
                items.push(item);
            }
        }
        items.sort_by_key(|item| item.meta.created_at);
        let mut history = Self {
            root,
            retention_days,
            trash,
            render,
            held: Vec::new(),
            items,
        };
        history.expire(now, None);
        Ok(history)
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn delete(&mut self, created_at: u64) -> io::Result<()> {
        let Some(index) = self
            .items
            .iter()
            .position(|item| item.meta.created_at == created_at)
        else {
            return Ok(());
        };
        discard(&self.items[index], self.trash)?;
        self.items.remove(index);
        self.held.retain(|(id, _)| *id != created_at);
        Ok(())
    }

    /// `mine`: links to go with it. Those of an item that the Trash refuses stay, and it is an error.
    pub fn delete_with(
        &mut self,
        created_at: u64,
        mine: &dyn Fn(&Upload) -> bool,
    ) -> io::Result<Vec<Upload>> {
        let mut items = self.items.iter_mut();
        let Some(item) = items.find(|item| item.meta.created_at == created_at) else {
            return Ok(Vec::new());
        };
        let before = item.meta.clone();
        let (links, others): (Vec<_>, _) = before.uploads.iter().cloned().partition(mine);
        if !links.is_empty() {
            // Put back from the Trash, the capture must not give out a dead link.
            let _ = item.change(Meta {
                uploads: others,
                ..before.clone()
            });
        }
        let deleted = self.delete(created_at);
        if deleted.is_err()
            && let Some(item) = self
                .items
                .iter_mut()
                .find(|item| item.meta.created_at == created_at)
            && item.meta.uploads != before.uploads
        {
            let _ = item.change(before);
        }
        deleted.map(|()| links)
    }

    pub(crate) fn find(&self, id: u64) -> Option<&Item> {
        self.items.iter().find(|item| item.meta.created_at == id)
    }

    fn change_of(&mut self, id: u64) -> io::Result<&mut Item> {
        let mut items = self.items.iter_mut();
        let gone = "This capture is no longer in the Library.";
        items
            .find(|item| item.meta.created_at == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, gone))
    }

    pub fn upload_item(&mut self, id: u64) -> io::Result<Option<UploadItem>> {
        let Some(mut item) = self.find(id).cloned() else {
            return Ok(None);
        };
        if item.shown().is_none() && item.meta.trim.is_none() {
            let contents = (self.render)(&item.file, &item.meta.document)?;
            item = self.edit(id, item.meta.document, &contents)?.clone();
        }
        let file = item.hand_out().ok_or(io::ErrorKind::NotFound)?;
        let hold = self.hold(id);
        Ok(Some(UploadItem { item, hold, file }))
    }

    pub fn item_of(&mut self, revision: Revision) -> io::Result<Option<UploadItem>> {
        match self.find(revision.item) {
            Some(item) if Revision::from(item) == revision => self.upload_item(revision.item),
            _ => Ok(None),
        }
    }

    /// The cuts among `revisions` whose export is to be made again.
    pub fn unmade(&mut self, revisions: &[Revision]) -> Vec<(Item, Hold)> {
        let items = revisions.iter().filter_map(|one| self.find(one.item));
        let cuts = items.filter(|item| item.meta.trim.is_some() && item.shown().is_none());
        let mut cuts: Vec<_> = cuts.map(|item| (item.clone(), Hold::default())).collect();
        for (item, hold) in &mut cuts {
            *hold = self.hold(item.meta.created_at);
        }
        cuts
    }

    pub fn save_upload(&mut self, save: Save) -> io::Result<bool> {
        let mut items = self.items.iter_mut();
        let Some(item) = items.find(|item| save.output.starts_with(item.directory())) else {
            return Ok(false);
        };
        let mut meta = item.meta.clone();
        if !save.apply(&mut meta) {
            return Ok(false);
        }
        item.change(meta)?;
        Ok(true)
    }

    /// The items that had one of `gone`.
    pub fn forget_links(&mut self, gone: &[Upload]) -> io::Result<Vec<u64>> {
        let mut changed = Vec::new();
        for item in &mut self.items {
            let mut meta = item.meta.clone();
            meta.uploads
                .retain(|link| !gone.iter().any(|one| one.is(link)));
            if meta.uploads.len() == item.meta.uploads.len() {
                continue;
            }
            item.change(meta)?;
            changed.push(item.meta.created_at);
        }
        Ok(changed)
    }

    pub fn public_ids(&self) -> HashSet<String> {
        let links = self.items.iter().flat_map(|item| &item.meta.uploads);
        links.map(|link| link.public_id.clone()).collect()
    }

    /// The web extends links and deletes them. `known`: those there were before the list was read.
    pub fn sync(&mut self, list: &List, known: &HashSet<String>, now: u64) -> io::Result<()> {
        let rows = list.by_id();
        for item in &mut self.items {
            let mut uploads = item.meta.uploads.clone();
            uploads.retain_mut(|link| {
                if !list.owns(link) || !known.contains(&link.public_id) {
                    return true;
                }
                if let Some(row) = rows.get(link.public_id.as_str()) {
                    link.expires_at = row.expires_at;
                    link.url.clone_from(&row.url);
                    return true;
                }
                link.expires_at <= list.time(now)
            });
            if uploads != item.meta.uploads {
                let meta = item.meta.clone();
                item.change(Meta { uploads, ..meta })?;
            }
        }
        self.expire(now, Some(list));
        Ok(())
    }

    /// A download of `row`: moves `file` in. `link`: while the server has it.
    pub fn bring(
        &mut self,
        link: Option<Upload>,
        row: &Row,
        file: &Path,
        size: PixelSize,
        now: u64,
    ) -> io::Result<()> {
        let name = row.local_name().ok_or(io::ErrorKind::Unsupported)?;
        let taken = |id: &u64| self.root.join(id.to_string()).exists();
        let created_at = (now..).find(|id| !taken(id)).expect("endless");
        let dir = self.root.join(created_at.to_string());
        let to = dir.join(name);
        let meta = Meta {
            captured_at: Some(row.captured()),
            updated_at: Some(row.updated()),
            uploads: link.into_iter().collect(),
            ..Meta::new(created_at, size)
        };
        fs::create_dir(&dir)?;
        // First what it is: without its link it would be uploaded or downloaded a second time.
        let written = meta.save(&dir.join(META));
        if let Err(error) = written.and_then(|()| fs::rename(file, &to)) {
            let _ = fs::remove_dir_all(&dir);
            return Err(error);
        }
        self.items.push(Item { file: to, meta });
        Ok(())
    }

    /// When its time here ends. `None`: never.
    pub fn due(&self, item: &Item) -> Option<u64> {
        let time = u64::from(self.retention_days) * DAY_MS;
        (!item.meta.keep).then(|| item.meta.created_at.saturating_add(time))
    }

    /// Takes `chosen` off this computer; those in use or kept stay. `list`: read for this.
    pub fn free(&mut self, chosen: &[Revision], list: Option<&List>, now: u64) -> Freed {
        let mut freed = Freed::default();
        self.held.retain(|(_, hold)| hold.strong_count() > 0);
        self.items.retain(|item| {
            let id = item.meta.created_at;
            let Some(revision) = chosen.iter().find(|one| one.item == id) else {
                return true;
            };
            let list = list.filter(|_| Revision::from(&*item) == *revision);
            let (shown, undo) = item.bytes();
            let bytes = shown + undo;
            let held = self.held.iter().any(|(held, _)| *held == id);
            let gone = (!held && !item.meta.keep).then(|| remove(item, list, self.trash, now));
            match gone {
                Some(Ok(true)) => freed.erased += bytes,
                Some(Ok(false)) => freed.trashed += 1,
                _ => freed.left += 1,
            }
            !matches!(gone, Some(Ok(_)))
        });
        freed
    }

    pub fn keep(&mut self, ids: &[u64], keep: bool) -> io::Result<()> {
        for item in &mut self.items {
            if ids.contains(&item.meta.created_at) && item.meta.keep != keep {
                let meta = Meta {
                    keep,
                    ..item.meta.clone()
                };
                item.change(meta)?;
            }
        }
        Ok(())
    }

    /// Not an edit: links and dates stay. A file given away before goes with its old name.
    pub fn rename(&mut self, id: u64, name: &str) -> io::Result<&Item> {
        let item = self.change_of(id)?;
        let name = format!("{}.{}", item.name_for(name), item.kind());
        let (file, render) = (item.file.with_file_name(&name), item.render());
        put(&item.file, &file)?;
        item.file = file;
        if let Some(render) = render {
            let _ = put(&render, &render.with_file_name(name));
        }
        Ok(item)
    }

    /// `name` is that of the file, `created_at` is epoch ms.
    pub fn add(
        &mut self,
        created_at: u64,
        name: &str,
        size: PixelSize,
        contents: &[u8],
    ) -> io::Result<()> {
        self.expire(created_at, None);
        let dir = self.root.join(created_at.to_string());
        fs::create_dir(&dir)?;
        let file = dir.join(name);
        write_atomic(&file, contents)?;
        let meta = Meta::new(created_at, size);
        meta.save(&dir.join(META))?;
        self.items.push(Item { file, meta });
        Ok(())
    }

    /// A recording: `file` is already in the directory named after `created_at`.
    pub fn adopt(&mut self, created_at: u64, file: PathBuf, size: PixelSize) -> io::Result<&Item> {
        self.expire(created_at, None);
        let meta = Meta::new(created_at, size);
        meta.save(&file.with_file_name(META))?;
        // Screenshots taken during the recording are newer.
        let newer = |item: &Item| item.meta.created_at <= created_at;
        let at = self.items.partition_point(newer);
        self.items.insert(at, Item { file, meta });
        Ok(&self.items[at])
    }

    /// A capture annotated before it was first saved. `original` is the capture without `document`,
    /// `contents` its output with it.
    pub fn add_edited(
        &mut self,
        created_at: u64,
        name: &str,
        size: PixelSize,
        original: &[u8],
        document: Document,
        contents: &[u8],
    ) -> io::Result<()> {
        self.expire(created_at, None);
        let dir = self.root.join(created_at.to_string());
        fs::create_dir(&dir)?;
        let meta = Meta {
            document,
            rev: 1,
            updated_at: Some(created_at),
            ..Meta::new(created_at, size)
        };
        // First what it hides.
        meta.save(&dir.join(META))?;
        let file = dir.join(name);
        write_atomic(&file, original)?;
        let item = Item { file, meta };
        let made = dir.join(MADE);
        write_synced(&made, contents)?;
        item.publish(&made)?;
        self.items.push(item);
        Ok(())
    }

    /// With the document it has: its render is made again.
    pub fn edit(
        &mut self,
        created_at: u64,
        document: Document,
        contents: &[u8],
    ) -> io::Result<&Item> {
        let item = self.change_of(created_at)?;
        let mut meta = item.meta.clone();
        if meta.document != document {
            meta.document = document;
            meta.rev += 1;
            meta.updated_at = Some(now());
        }
        let made = item.directory().join(MADE);
        let made = (meta.document != Document::default()).then_some(&*made);
        if let Some(made) = made {
            write_synced(made, contents)?;
        }
        item.revise(meta, made)?;
        Ok(item)
    }

    /// The item when it shows `document` already, and there is a file of it.
    pub fn unchanged(&self, created_at: u64, document: &Document) -> Option<&Item> {
        let item = self.find(created_at)?;
        (item.meta.document == *document && item.shown().is_some()).then_some(item)
    }

    /// With the range it has: `rendered` is its export made again.
    pub fn trim(
        &mut self,
        id: u64,
        range: Option<Range>,
        rendered: Option<&Path>,
    ) -> io::Result<&Item> {
        let item = self.change_of(id)?;
        if !matches!(&*item.kind(), "gif" | "mp4") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "This item is not a recording.",
            ));
        }
        let mut meta = item.meta.clone();
        if meta.trim != range {
            meta.trim = range;
            meta.rev += 1;
            meta.updated_at = Some(now());
        } else if item.shown().is_some() {
            return Ok(item);
        }
        let made = match range {
            Some(range) => {
                let made = rendered.filter(|_| range.start < range.end);
                Some(made.ok_or_else(|| io::Error::other("The trim export is missing."))?)
            }
            None => None,
        };
        item.revise(meta, made)?;
        Ok(item)
    }

    /// `rendered` is of `range`: nothing if that is no longer the cut.
    pub fn remake(&mut self, id: u64, range: Option<Range>, rendered: &Path) -> io::Result<()> {
        match self.find(id) {
            Some(item) if item.meta.trim == range => self.trim(id, range, Some(rendered)).map(drop),
            _ => Ok(()),
        }
    }

    pub fn hold(&mut self, created_at: u64) -> Hold {
        let hold = Hold::default();
        self.held.push((created_at, Arc::downgrade(&hold)));
        hold
    }

    pub fn set_retention(&mut self, retention_days: u16, now: u64) {
        self.retention_days = retention_days;
        self.expire(now, None);
    }

    /// `list`: read just now.
    fn expire(&mut self, now: u64, list: Option<&List>) {
        let retention = u64::from(self.retention_days) * DAY_MS;
        self.held.retain(|(_, hold)| hold.strong_count() > 0);
        self.items.retain(|item| {
            let created_at = item.meta.created_at;
            let held = self.held.iter().any(|(item, _)| *item == created_at);
            let due = created_at.saturating_add(retention) < now;
            if !due || held || item.meta.keep {
                return true;
            }
            // What is refused is tried again.
            remove(item, list, self.trash, now).is_err()
        });
        let used = |item: &&Item| self.held.iter().any(|(id, _)| *id == item.meta.created_at);
        for item in self.items.iter().filter(|item| !used(item)) {
            sweep(item, now);
        }
    }
}

/// Its render goes a day after it was made or given away, anything else in that folder at once.
fn sweep(item: &Item, now: u64) {
    let is_young = |file: &Path| {
        let made = fs::metadata(file).and_then(|file| file.modified());
        let at = made.map_or(0, |at| {
            at.duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        });
        at as u64 + DAY_MS >= now
    };
    let shared = item.directory().join(SHARED);
    let Ok(files) = fs::read_dir(&shared) else {
        return;
    };
    let render = item.render().filter(|_| item.is_edited());
    for file in files.flatten().map(|entry| entry.path()) {
        if Some(&file) != render.as_ref() || !is_young(&file) {
            let _ = fs::remove_file(file);
        }
    }
    let _ = fs::remove_dir(shared);
}

pub fn has_captures(root: &Path) -> bool {
    let mut entries = fs::read_dir(root).into_iter().flatten().flatten();
    entries.any(|entry| {
        let id = entry.file_name().to_str().map(str::parse::<u64>);
        matches!(id, Some(Ok(_))) && entry.path().join(META).exists()
    })
}

/// What a clean-up did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Freed {
    /// Bytes.
    pub erased: u64,
    pub trashed: usize,
    pub left: usize,
}

impl std::ops::Add for Freed {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            erased: self.erased + other.erased,
            trashed: self.trashed + other.trashed,
            left: self.left + other.left,
        }
    }
}

/// The only place where a capture is erased for good: `list` was read for this, and the server had
/// the same bytes. Else the Trash. `true`: erased.
fn remove(item: &Item, list: Option<&List>, trash: Trash, now: u64) -> io::Result<bool> {
    if list.is_some_and(|list| item.is_online(list, now)) {
        erase(item).map(|()| true)
    } else {
        discard(item, trash).map(|()| false)
    }
}

fn erase(item: &Item) -> io::Result<()> {
    let dir = item.directory();
    // Half erased, a start would take what is left for a capture: it sweeps this name.
    let deleted = dir.with_file_name(format!("{DELETED}{}", item.meta.created_at));
    match fs::rename(dir, &deleted) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let _ = fs::remove_dir_all(deleted);
    Ok(())
}

/// To the Trash: whoever misses it finds it there.
fn discard(item: &Item, trash: Trash) -> io::Result<()> {
    match trash(item.directory()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn is_media(file: &Path) -> bool {
    let kind = file.extension().and_then(|kind| kind.to_str());
    kind.is_some_and(|kind| MEDIA.contains(&kind))
}

/// Of 0.8.2 and older, to go with them: the capture in `original.png` beside its render, the name in
/// `meta.json`, files for others in folders of revisions. Every step can come again. Without a
/// readable `meta.json` nothing is touched: the marks are lost.
fn convert(dir: &Path) -> io::Result<()> {
    let original = dir.join("original.png");
    let retina_original = dir.join(".retina-original.tmp");
    let (mut file, mut old) = (None, Vec::new());
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.unwrap_or_default();
        let rev = name.strip_suffix("-shared").unwrap_or(name);
        if rev.parse::<u64>().is_ok() && path.is_dir() || name == "export.json" {
            old.push(path);
        } else if is_media(&path) && path != original {
            file = Some(path);
        }
    }
    let metadata = dir.join(META);
    let meta = Meta::load(&metadata);
    if original.exists() {
        let meta = meta.as_ref().map_err(|error| error.kind())?;
        let document = &meta.document;
        if meta.legacy_output_rev.as_u64() == Some(meta.rev)
            && meta.trim.is_none()
            && document.annotations.is_empty()
            && document.crop.is_none()
            && let Some(size) = document.output_size
            && Some(size) == in_points(meta.size, 2.0)
            && let Some(output) = &file
            && output.extension().is_some_and(|kind| kind == "png")
            && png_size(output)? == Some(size)
        {
            // Until the metadata is saved, this name keeps the native file and records which PNG to keep.
            put(&original, &retina_original)?;
        } else {
            let to = file.unwrap_or_else(|| dir.join(format!("{}.png", meta.created_at)));
            put(&original, &to)?;
            file = Some(to);
        }
    }
    let (Ok(mut meta), Some(file)) = (meta, file) else {
        return Ok(());
    };
    let retina_size = if retina_original.exists() {
        meta.document.output_size.take()
    } else {
        None
    };
    if let Some(size) = retina_size {
        meta.size = size;
    }
    if let Some(name) = meta.name.take() {
        let item = Item { file, meta };
        let name = format!("{}.{}", item.name_for(&name), item.kind());
        put(&item.file, &item.file.with_file_name(name))?;
        item.meta.save(&metadata)?;
    } else if retina_size.is_some() {
        meta.save(&metadata)?;
    }
    for path in old {
        if path.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
        #[cfg(test)]
        tests::written();
    }
    Ok(())
}

/// `None`: nothing to show in this directory. An error: not shown, and left alone.
fn load(dir: &Path, recover: impl Fn(&Path) -> io::Result<PixelSize>) -> io::Result<Option<Item>> {
    let mut file = None;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|kind| kind == "tmp") {
            fs::remove_file(&path)?;
        } else if is_media(&path) {
            file = Some(path);
        }
    }
    let path = dir.join(META);
    let meta = match Meta::load(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        // Its marks are lost, and one of them can have hidden something.
        known => Some(known?),
    };
    let Some(file) = file else {
        // Killed before the file was there.
        if fs::read_dir(dir)?.count() == 1 && meta.is_some() {
            fs::remove_file(&path)?;
        }
        let _ = fs::remove_dir(dir);
        return Ok(None);
    };
    if let Some(meta) = meta {
        return Ok(Some(Item { file, meta }));
    }
    let size = if file.extension().is_some_and(|kind| kind == "png") {
        let Some(size) = png_size(&file)? else {
            return Ok(None);
        };
        size
    } else {
        match recover(&file) {
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                // Killed before the first picture was in the file.
                fs::remove_file(&file)?;
                let _ = fs::remove_dir(dir);
                return Ok(None);
            }
            size => size?,
        }
    };
    let id = dir.file_name().and_then(|name| name.to_str()?.parse().ok());
    let meta = Meta::new(id.unwrap_or_default(), size);
    meta.save(&path)?;
    Ok(Some(Item { file, meta }))
}

/// `None`: not a PNG.
pub(crate) fn png_size(file: &Path) -> io::Result<Option<PixelSize>> {
    let mut header = [0; 24];
    let read = File::open(file)?.read(&mut header)?;
    if read < header.len() || !header.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok(None);
    }
    let number = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
    Ok(Some(PixelSize {
        width: number(16),
        height: number(20),
    }))
}

/// Readers see the old content or the new one. A crash can leave `<path>.tmp` behind.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    write_synced(temp.as_ref(), bytes)?;
    put(temp.as_ref(), path)
}

/// Without the sync a power loss can keep a later rename and lose the bytes.
fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn put(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    #[cfg(test)]
    tests::written();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Duration;

    use serde_json::Value;

    use super::*;
    use crate::document::{Annotation, PALETTE, Shape, Style};
    use crate::editor::{Editor, tests::assert_opens_without_a_store};
    use crate::geometry::Point;
    use crate::keymap::{Keymap, Platform};

    thread_local! {
        /// The directory to copy after every write, and the copies.
        static WRITES: RefCell<Option<(PathBuf, Vec<PathBuf>)>> = const { RefCell::new(None) };
    }

    pub fn written() {
        fn copy_dir(from: &Path, to: &Path) {
            fs::create_dir_all(to).unwrap();
            for entry in fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.path().is_dir() {
                    copy_dir(&entry.path(), &target);
                } else {
                    fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        WRITES.with_borrow_mut(|writes| {
            if let Some((root, copies)) = writes {
                let copy = root.with_extension(format!("copy{}", copies.len()));
                copy_dir(root, &copy);
                copies.push(copy);
            }
        });
    }

    fn drop_unknown(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields.remove("futureField");
                fields.values_mut().for_each(drop_unknown);
            }
            Value::Array(items) => items.iter_mut().for_each(drop_unknown),
            _ => {}
        }
    }

    /// The fixture is the stored format: changing it needs a migration.
    #[test]
    fn meta_survives_a_round_trip_and_ignores_unknown_fields() {
        let fixture = include_str!("../testdata/meta.json");
        let meta: Meta = serde_json::from_str(fixture).unwrap();
        let path = std::env::temp_dir().join(format!("shot-meta-{}.json", std::process::id()));
        fs::write(&path, "old").unwrap();
        meta.save(&path).unwrap();
        let (saved, loaded) = (fs::read(&path).unwrap(), Meta::load(&path));
        fs::remove_file(&path).unwrap();

        assert_eq!(loaded.unwrap(), meta);
        let marks = &meta.document.annotations;
        assert!(marks.iter().all(|mark| mark.style.opacity == 100));
        let mut expected: Value = serde_json::from_str(fixture).unwrap();
        drop_unknown(&mut expected);
        assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), expected);
    }

    /// Beside the history.
    fn to_trash(dir: &Path) -> io::Result<()> {
        let trash = dir.parent().unwrap().with_extension("trash");
        fs::create_dir_all(&trash)?;
        fs::rename(dir, trash.join(dir.file_name().unwrap()))
    }

    struct Root(PathBuf);

    impl Root {
        fn new(test: &str) -> Self {
            let name = format!("shot-{test}-{}", std::process::id());
            let root = std::env::temp_dir().join(name);
            let root = Self(root);
            root.clear();
            root
        }

        fn clear(&self) {
            let _ = fs::remove_dir_all(&self.0);
            let _ = fs::remove_dir_all(self.trash());
        }

        fn trash(&self) -> PathBuf {
            self.0.with_extension("trash")
        }

        fn open(&self, now: u64) -> History {
            let render =
                Box::new(|_: &Path, document: &Document| Ok(rendered(document.annotations.len())));
            let recover = |file: &Path| {
                if fs::read(file)? == b"playable" {
                    fs::write(file, "whole")?;
                    Ok(SIZE)
                } else if fs::read(file)? == b"empty" {
                    Err(io::ErrorKind::InvalidData.into())
                } else {
                    Err(io::Error::other("full disk"))
                }
            };
            History::open(self.0.clone(), now, 30, to_trash, render, recover).unwrap()
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            self.clear();
        }
    }

    const SIZE: PixelSize = PixelSize {
        width: 3,
        height: 2,
    };

    fn png() -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend([0, 0, 0, 3, 0, 0, 0, 2, 8, 6]);
        png
    }

    #[test]
    fn a_kill_between_any_two_writes_of_a_capture_loses_nothing_written() {
        let root = Root::new("kill");
        root.open(1).add(1, "a.png", SIZE, &png()).unwrap();
        let dir = |id: &str| {
            let dir = root.0.join(id);
            fs::create_dir(&dir).unwrap();
            dir
        };
        dir("2");
        fs::write(dir("3").join("b.png.tmp"), "half").unwrap();
        let written = dir("4");
        fs::write(written.join("c.png"), png()).unwrap();
        fs::write(written.join("meta.json.tmp"), "{").unwrap();

        let history = root.open(1);
        let sizes: Vec<_> = history.items().iter().map(|item| item.meta.size).collect();
        assert_eq!(sizes, [SIZE, SIZE]);
        assert!(!root.0.join("2").exists() && !root.0.join("3").exists());
        assert!(written.join("meta.json").exists() && !written.join("meta.json.tmp").exists());
        assert_eq!(root.open(1).items(), history.items());
    }

    #[test]
    fn an_interrupted_recording_is_recovered_and_only_an_empty_one_goes() {
        let root = Root::new("recording");
        let mut history = root.open(1);
        let dir = |id: &str| {
            let dir = root.0.join(id);
            fs::create_dir(&dir).unwrap();
            dir.join("a.mp4")
        };
        let finished = dir("2");
        fs::write(&finished, "whole").unwrap();
        history.add(3, "b.png", SIZE, &png()).unwrap();
        history.adopt(2, finished.clone(), SIZE).unwrap();
        assert_eq!(history.items()[0].file, finished);
        assert_eq!(root.open(3).items(), history.items());

        let (killed, broken, empty) = (dir("4"), dir("5"), dir("6"));
        fs::write(&empty, "empty").unwrap();
        fs::write(&killed, "playable").unwrap();
        fs::write(killed.with_extension("mp4.tmp"), "half").unwrap();
        fs::write(&broken, "in doubt").unwrap();
        let history = root.open(3);
        assert_eq!(history.items().len(), 3);
        assert_eq!(history.items()[2].file, killed);
        // The time of the recording, not of the recovery.
        assert_eq!(history.items()[2].meta.created_at, 4);
        assert!(!root.0.join("6").exists());
        assert_eq!(fs::read(&killed).unwrap(), b"whole");
        assert!(!killed.with_extension("mp4.tmp").exists() && broken.exists());
    }

    #[test]
    fn a_capture_with_damaged_metadata_is_not_shown_and_stays() {
        let root = Root::new("damaged");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        history.edit(1, document(1), b"redacted").unwrap();
        let dir = root.0.join("1");
        fs::write(dir.join(META), "{\"format\":1}").unwrap();
        assert!(root.open(1).items().is_empty());
        assert_eq!(fs::read(dir.join("a.png")).unwrap(), png());
        assert!(dir.join("shared/a.png").exists());

        // A download that was killed before its file was there.
        let dir = root.0.join("5");
        fs::create_dir_all(&dir).unwrap();
        Meta::new(5, SIZE).save(&dir.join(META)).unwrap();
        assert!(root.open(1).items().is_empty() && !dir.exists());
    }

    fn document(steps: usize) -> Document {
        let step = Annotation {
            shape: Shape::Step {
                center: Point::new(1.0, 1.0),
            },
            style: Style {
                color: PALETTE[0],
                width: 4.0,
                dashed: false,
                opacity: 100,
            },
            cut: false,
        };
        Document {
            annotations: vec![step; steps],
            ..Document::default()
        }
    }

    /// Runs `write` and calls `check` with a copy of the directory as every rename left it.
    fn after_every_write(root: &Root, write: impl FnOnce(), check: impl Fn(&Root, usize)) {
        WRITES.with(|writes| writes.replace(Some((root.0.clone(), Vec::new()))));
        write();
        let (_, copies) = WRITES.with(|writes| writes.take()).unwrap();
        assert!(copies.len() > 1);
        for (index, copy) in copies.into_iter().enumerate() {
            check(&Root(copy), index);
        }
    }

    fn rendered(steps: usize) -> Vec<u8> {
        format!("rendered {steps}").into()
    }

    /// The render there is, if any, and what is handed out are of the document there is.
    fn check(history: &mut History, index: usize) -> Document {
        let [item] = history.items() else {
            panic!("one item after write {index}");
        };
        let document = item.meta.document.clone();
        let (file, steps) = (item.file.clone(), document.annotations.len());
        let render = item.render().map(|file| fs::read(file).unwrap());
        assert!(
            render.is_none_or(|render| render == rendered(steps)),
            "{index}"
        );
        let given = history.upload_item(1).unwrap().unwrap().file;
        let expected = if steps == 0 { png() } else { rendered(steps) };
        assert_eq!(fs::read(given).unwrap(), expected, "write {index}");
        assert_eq!(fs::read(file).unwrap(), png());
        document
    }

    #[test]
    fn a_kill_between_any_two_writes_of_an_edit_never_leaves_an_older_render() {
        let root = Root::new("kill-edit");
        let mut history = root.open(1);
        let write = || {
            let first = history.add_edited(1, "a.png", SIZE, &png(), document(1), &rendered(1));
            first.unwrap();
        };
        after_every_write(&root, write, |copy, index| {
            let mut history = copy.open(1);
            // First comes what is to be hidden, then the capture.
            assert_eq!(history.items().len(), usize::from(index > 0));
            if index > 0 {
                assert_eq!(check(&mut history, index), document(1));
            }
        });
        for (before, after) in [(1, 2), (2, 1), (1, 0)] {
            let write = || {
                let edited = history.edit(1, document(after), &rendered(after));
                edited.unwrap();
            };
            after_every_write(&root, write, |copy, index| {
                let now = check(&mut copy.open(1), index);
                assert!([before, after].map(document).contains(&now));
            });
            assert_eq!(check(&mut root.open(1), 99), document(after));
        }
        assert_eq!(root.open(1).items(), history.items());
    }

    #[test]
    fn a_library_of_0_8_2_is_converted_whatever_step_it_is_killed_at() {
        let root = Root::new("convert");
        let write = |file: &str, contents: &[u8]| {
            let file = root.0.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents).unwrap();
        };
        let meta = |id: u64, name: &str, document: Document, trim: Option<Range>| {
            let meta = Meta {
                document,
                rev: 2,
                trim,
                ..Meta::new(id, SIZE)
            };
            let mut meta = serde_json::to_value(meta).unwrap();
            meta["outputRev"] = 1.into();
            if !name.is_empty() {
                meta["name"] = name.into();
            }
            write(&format!("{id}/{META}"), meta.to_string().as_bytes());
        };
        let png = &png()[..];
        let range = Range { start: 5, end: 15 };
        // Edited, named, with a render that was still to come.
        meta(1, "Orders", document(1), None);
        write("1/a.png", b"old render");
        write("1/original.png", png);
        write("1/0/a.png", png);
        write("1/export.json", b"{}");
        meta(2, "", Document::default(), Some(range));
        write("2/a.mp4", b"movie");
        write("2/2/a.mp4", b"cut");
        write("2/2-shared/Film.mp4", b"cut");
        meta(3, "a: b", Document::default(), None);
        write("3/a.png", png);
        fs::create_dir(root.0.join("3/shared")).unwrap();
        // Killed before the first render.
        meta(4, "", document(1), None);
        write("4/original.png", png);
        for id in [5, 6] {
            write(&format!("{id}/a.png"), b"render");
            write(&format!("{id}/original.png"), png);
        }
        write(&format!("5/{META}"), b"{");

        let native = PixelSize {
            width: 7,
            height: 5,
        };
        let points = SIZE;
        let mut original = png.to_vec();
        original[16..20].copy_from_slice(&native.width.to_be_bytes());
        original[20..24].copy_from_slice(&native.height.to_be_bytes());
        let upload = Upload {
            account: "a".into(),
            server: "s".into(),
            public_id: "retina".into(),
            url: "https://example.test/m/retina".into(),
            output_rev: 1,
            expires_at: 20,
        };
        let mut retina = Meta {
            captured_at: Some(5),
            updated_at: Some(6),
            rev: 1,
            uploads: vec![upload.clone()],
            ..Meta::new(7, native)
        };
        retina.document.output_size = Some(points);
        let mut legacy = serde_json::to_value(&retina).unwrap();
        legacy["outputRev"] = 1.into();
        legacy["name"] = "Retina".into();
        write("7/original.png", &original);
        write("7/a.png", png);
        write("7/meta.json", legacy.to_string().as_bytes());
        retina.document = Document::default();
        retina.size = points;

        let state = |root: &Root| -> Vec<_> {
            let mut history = root.open(1);
            let item = history.find(7).unwrap();
            assert_eq!(item.meta, retina);
            assert_eq!(item.reusable_upload("a", "s", 1), Some(&upload));
            assert_eq!(png_size(&item.file).unwrap(), Some(item.meta.size));
            assert_eq!(item.shown().as_ref(), Some(&item.file));
            assert!(!item.directory().join(SHARED).exists());
            let ids: Vec<_> = history
                .items()
                .iter()
                .map(|one| one.meta.created_at)
                .collect();
            let files = history.items().iter().map(|one| {
                let inside = fs::read_dir(one.directory()).unwrap();
                let file = one.file.strip_prefix(&root.0).unwrap().to_owned();
                (file, one.meta.trim, inside.count())
            });
            let files: Vec<_> = files.collect();
            let given = ids.iter().map(|id| {
                let given = history.upload_item(*id).ok().flatten();
                given.map(|one| fs::read(one.file).unwrap())
            });
            files.into_iter().zip(given).collect()
        };
        let file = |file: &str, trim| (PathBuf::from(file), trim, 2);
        let expected = vec![
            (file("1/Orders.png", None), Some(rendered(1))),
            (file("2/a.mp4", Some(range)), None),
            (file("3/a- b.png", None), Some(png.to_vec())),
            (file("4/4.png", None), Some(rendered(1))),
            (file("7/Retina.png", None), Some(png.to_vec())),
        ];
        let convert = || {
            root.open(1);
        };
        after_every_write(&root, convert, |copy, index| {
            assert_eq!(state(copy), expected, "after write {index}");
        });
        assert_eq!(state(&root), expected);
        let history = root.open(1);
        let item = history.find(7).unwrap();
        let platform = Platform::Mac;
        let image = crate::canvas::Image::new(points, vec![0; 24]);
        let mut editor = Editor::new(
            platform,
            std::rc::Rc::new(Keymap::new(platform)),
            image,
            1.0,
            item.clone(),
            Default::default(),
        );
        assert_opens_without_a_store(&mut editor, item);
        for id in [5, 6] {
            let original = root.0.join(format!("{id}/original.png"));
            assert_eq!(fs::read(original).unwrap(), png, "left alone");
        }
    }

    #[test]
    fn a_render_goes_a_day_after_it_was_given_away_but_not_while_it_is_used() {
        let root = Root::new("sweep");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        history.keep(&[1], true).unwrap();
        history.edit(1, document(1), &rendered(1)).unwrap();
        let render = root.0.join("1/shared/a.png");
        let old = SystemTime::now() - Duration::from_millis(2 * DAY_MS);
        let age = || {
            let file = File::options().write(true).open(&render).unwrap();
            file.set_modified(old).unwrap();
        };
        age();
        let given = history.upload_item(1).unwrap().unwrap();
        history.expire(now(), None);
        assert!(render.exists(), "given away just now");
        age();
        history.expire(now(), None);
        assert!(render.exists(), "in use");
        drop(given);
        history.expire(now(), None);
        assert!(!render.parent().unwrap().exists());
        let given = history.upload_item(1).unwrap().unwrap();
        assert_eq!(fs::read(given.file).unwrap(), rendered(1));
        assert_eq!(given.item.meta.rev, 1, "its links stay");
    }

    #[test]
    fn a_new_name_is_that_of_the_files_and_leaves_links_and_dates() {
        let root = Root::new("rename");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        history.edit(1, document(1), &rendered(1)).unwrap();
        let before = history.items()[0].clone();
        let stale = root.0.join("1/shared/old name.png");
        fs::write(&stale, "older").unwrap();
        history.edit(1, document(1), &rendered(1)).unwrap();
        assert!(!stale.exists());
        let rename = || {
            history.rename(1, "Orders").unwrap();
        };
        after_every_write(&root, rename, |copy, index| {
            let given = copy.open(1).upload_item(1).unwrap().unwrap();
            assert!(given.file.ends_with("1/shared/Orders.png"), "{index}");
            assert_eq!(fs::read(&given.file).unwrap(), rendered(1));
            let shared = fs::read_dir(copy.0.join("1/shared")).unwrap();
            assert_eq!(shared.count(), 1, "the old one is gone");
        });
        let renamed = &history.items()[0];
        assert_eq!(renamed.meta, before.meta);
        assert!(renamed.render().is_some() && !before.file.exists());
        assert_eq!(root.open(1).items(), history.items());
    }

    #[test]
    fn no_name_leaves_its_folder_or_is_refused_by_a_system() {
        let root = Root::new("names");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let long = "\u{1f600}".repeat(90);
        for (name, file) in [
            ("../../b", "-..-b.png"),
            (" a:b\\c\n. ", "a-b-c-.png"),
            ("original", "Capture.png"),
            ("nul.txt", "Capture.png"),
            ("com10", "com10.png"),
            (" .. ", "com10.png"),
            (&long, &format!("{}.png", &long[..240])),
        ] {
            let item = history.rename(1, name).unwrap();
            let expected = root.0.join("1").join(file);
            assert_eq!(item.file, expected);
            assert!(expected.is_file());
        }
    }

    #[test]
    fn deletion_moves_the_whole_trimmed_item_and_ignores_repeated_delete() {
        let root = Root::new("trash-source");
        let mut history = root.open(3);
        history.add(1, "a.mp4", SIZE, b"untrimmed").unwrap();
        history.add(2, "b.png", SIZE, &png()).unwrap();
        let temp = root.0.join("1/.trim-export.tmp");
        fs::write(&temp, b"trimmed").unwrap();
        let item = history
            .trim(1, Some(Range { start: 5, end: 15 }), Some(&temp))
            .unwrap();
        let revision = Revision::from(item);
        let given = history.item_of(revision).unwrap().unwrap();
        let destination = root.trash().join("1");
        history.delete(1).unwrap();
        history.delete(1).unwrap();
        assert!(!given.file.exists());
        assert!(history.item_of(revision).unwrap().is_none());
        assert_eq!(fs::read(destination.join("a.mp4")).unwrap(), b"untrimmed");
        assert_eq!(
            fs::read(destination.join("shared/a.mp4")).unwrap(),
            b"trimmed"
        );
        assert_eq!(root.open(3).items(), history.items());
        assert_eq!(history.items()[0].meta.created_at, 2);
    }

    #[test]
    fn recovery_sweeps_an_interrupted_expiry_before_reading_media() {
        let root = Root::new("expiry-cleanup");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let deleted = root.0.join(format!("{DELETED}1"));
        fs::rename(root.0.join("1"), &deleted).unwrap();
        fs::remove_file(deleted.join(META)).unwrap();
        assert!(root.open(DAY_MS).items().is_empty());
        assert!(!deleted.exists());
    }

    #[test]
    fn a_cut_and_its_export_come_together_and_an_older_export_never_replaces_it() {
        let root = Root::new("kill-trim");
        let mut history = root.open(1);
        history.add(1, "a.mp4", SIZE, b"untrimmed").unwrap();
        let temp = root.0.join("1/.trim-export.tmp");
        let cut = |start| Some(Range { start, end: 15 });
        fs::write(&temp, b"5").unwrap();
        history.trim(1, cut(5), Some(&temp)).unwrap();
        let write = || {
            fs::write(&temp, b"6").unwrap();
            written();
            history.trim(1, cut(6), Some(&temp)).unwrap();
        };
        after_every_write(&root, write, |copy, index| {
            let history = copy.open(1);
            let item = &history.items()[0];
            let render = item.render().map(|file| fs::read(file).unwrap());
            let start = item.meta.trim.unwrap().start;
            let own = start.to_string().into_bytes();
            assert!(render.is_none_or(|render| render == own), "write {index}");
            assert_eq!(fs::read(&item.file).unwrap(), b"untrimmed");
        });

        fs::write(&temp, b"5").unwrap();
        history.remake(1, cut(5), &temp).unwrap();
        let given = history.items()[0].hand_out().unwrap();
        assert_eq!(fs::read(&given).unwrap(), b"6");
        assert!(history.trim(1, cut(7), None).is_err());
        assert_eq!(history.items()[0].meta.trim, cut(6));

        fs::remove_file(given).unwrap();
        let revision = Revision::from(&history.items()[0]);
        assert_eq!(history.unmade(&[revision]).len(), 1);
        assert!(history.item_of(revision).is_err(), "the original is not it");
        fs::write(&temp, b"6").unwrap();
        history.remake(1, cut(6), &temp).unwrap();
        let given = history.item_of(revision).unwrap().unwrap();
        assert_eq!(fs::read(&given.file).unwrap(), b"6");

        let save = |output_rev| Save {
            output: given.file.clone(),
            upload: Upload {
                account: "test@example.test".into(),
                server: "https://example.test".into(),
                public_id: "trimmed".into(),
                url: "https://example.test/trimmed".into(),
                output_rev,
                expires_at: 0,
            },
        };
        assert!(history.save_upload(save(revision.output)).unwrap());
        assert!(!history.save_upload(save(revision.output - 1)).unwrap());
        history.trim(1, None, None).unwrap();
        assert!(!given.file.parent().unwrap().exists());
        let item = &history.items()[0];
        assert_eq!(item.hand_out(), Some(item.file.clone()));
        assert_eq!(root.open(1).items(), history.items());
    }

    #[test]
    fn only_items_past_retention_go_to_the_trash_and_kept_ones_stay() {
        let root = Root::new("retention");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        history.add(2, "b.png", SIZE, &png()).unwrap();
        history.add(3, "c.png", SIZE, &png()).unwrap();
        history.keep(&[1], true).unwrap();
        let mut history = root.open(30 * DAY_MS + 3);
        let ids = |history: &History| -> Vec<_> {
            let items = history.items().iter();
            items.map(|item| item.meta.created_at).collect()
        };
        assert_eq!(ids(&history), [1, 3]);
        assert!(root.trash().join("2/b.png").exists());
        history.keep(&[1], false).unwrap();
        history.set_retention(30, 30 * DAY_MS + 3);
        assert_eq!(ids(&history), [3]);
        assert!(root.trash().join("1/a.png").exists());
    }

    /// As uploaded and read back at `read_at`.
    fn cloud(read_at: u64, rows: &[(&str, &[u8], u64)]) -> List {
        let row = |(id, bytes, expires_at): &(&str, &[u8], u64)| Row {
            public_id: (*id).into(),
            url: String::new(),
            file_name: String::new(),
            content_type: "image/png".into(),
            size_bytes: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)),
            created_at: 1,
            captured_at: None,
            updated_at: None,
            expires_at: *expires_at,
        };
        List {
            account: "a".into(),
            server: "s".into(),
            read_at,
            server_now: 0,
            space: Default::default(),
            rows: rows.iter().map(row).collect(),
        }
    }

    #[test]
    fn only_what_the_server_has_the_same_and_for_long_is_erased_the_rest_goes_to_the_trash() {
        let root = Root::new("cloud");
        let mut history = root.open(1);
        let late = 30 * DAY_MS + 9;
        let safe = late + SAFE_MS + 1;
        let png = &png()[..];
        // The same, another file, ends soon, deleted on the web, edited, not asked about.
        for id in 1..=6 {
            history.add(id, "a.png", SIZE, png).unwrap();
        }
        history.edit(5, document(1), png).unwrap();
        let known: HashSet<_> = (1..=5).map(|id| id.to_string()).collect();
        let list = cloud(
            late,
            &[
                ("1", png, safe),
                ("2", b"other", safe),
                ("3", png, safe - 2),
                ("5", png, safe),
            ],
        );
        for item in &mut history.items {
            let id = item.meta.created_at.to_string();
            let link = Upload {
                account: "a".into(),
                server: "s".into(),
                public_id: id,
                url: String::new(),
                output_rev: item.meta.rev,
                expires_at: safe,
            };
            item.meta.uploads.push(link);
        }
        let ids = |history: &History| -> Vec<_> {
            let items = history.items().iter();
            items.map(|item| item.meta.created_at).collect()
        };
        // Their links are as before, whatever the list says.
        history.sync(&list, &known, late).unwrap();
        assert!(ids(&history).is_empty());
        let mut trash: Vec<_> = fs::read_dir(root.trash())
            .unwrap()
            .map(|dir| dir.unwrap().file_name().into_string().unwrap())
            .collect();
        trash.sort();
        assert_eq!(trash, ["2", "3", "4", "5", "6"]);
        assert!(!root.0.join("1").exists());
    }

    #[test]
    fn a_clean_up_leaves_what_is_kept_or_in_use_and_erases_only_what_was_asked_about() {
        let root = Root::new("free");
        let mut history = root.open(1);
        let png = &png()[..];
        let safe = SAFE_MS + 100;
        for id in 1..=5 {
            history.add(id, "a.png", SIZE, png).unwrap();
        }
        for item in &mut history.items[..2] {
            item.meta.uploads.push(Upload {
                account: "a".into(),
                server: "s".into(),
                public_id: "same".into(),
                url: String::new(),
                output_rev: 0,
                expires_at: safe,
            });
        }
        history.keep(&[3], true).unwrap();
        let hold = history.hold(4);
        let list = cloud(5, &[("same", png, safe)]);
        let chosen = [1, 3, 4].map(|item| Revision { item, output: 0 });
        let freed = history.free(&chosen, Some(&list), 5);
        let expected = Freed {
            erased: png.len() as u64,
            trashed: 0,
            left: 2,
        };
        assert_eq!(freed, expected);
        drop(hold);
        // Nobody asked the server for this one.
        let freed = history.free(&[Revision { item: 2, output: 0 }], None, 5);
        assert_eq!((freed.erased, freed.trashed), (0, 1));
        // Another version than the one that was chosen.
        history.items[1].meta.uploads = vec![Upload {
            account: "a".into(),
            server: "s".into(),
            public_id: "same".into(),
            url: String::new(),
            output_rev: 0,
            expires_at: safe,
        }];
        history.items[2].meta.uploads = history.items[1].meta.uploads.clone();
        let freed = history.free(&[Revision { item: 4, output: 1 }], Some(&list), 5);
        assert_eq!((freed.erased, freed.trashed), (0, 1));
        // The web has made it end sooner than is known here.
        let soon = cloud(5, &[("same", png, 6)]);
        let freed = history.free(&[Revision { item: 5, output: 0 }], Some(&soon), 5);
        assert_eq!((freed.erased, freed.trashed), (0, 1));
        assert!(!root.trash().join("1").exists() && root.trash().join("2").exists());
    }

    #[test]
    fn the_list_of_the_server_changes_only_links_it_was_asked_about() {
        let root = Root::new("sync");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let link = |id: &str, account: &str| Upload {
            account: account.into(),
            server: "s".into(),
            public_id: id.into(),
            url: String::new(),
            output_rev: 0,
            expires_at: 50,
        };
        let uploads = [
            ("extended", "a"),
            ("deleted", "a"),
            ("foreign", "b"),
            ("new", "a"),
        ];
        let meta = Meta {
            uploads: uploads.map(|(id, account)| link(id, account)).into(),
            ..history.items[0].meta.clone()
        };
        history.items[0].change(meta).unwrap();
        let mut known = history.public_ids();
        known.remove("new");
        history
            .sync(&cloud(2, &[("extended", b"", 90)]), &known, 2)
            .unwrap();
        let items = root.open(1);
        let links = items.items()[0].meta.uploads.iter();
        let left: Vec<_> = links
            .map(|link| (link.public_id.as_str(), link.expires_at))
            .collect();
        assert_eq!(left, [("extended", 90), ("foreign", 50), ("new", 50)]);
        let chosen_before = link("extended", "a");
        assert_eq!(history.forget_links(&[chosen_before]).unwrap(), [1]);
    }

    #[test]
    fn an_item_in_use_expires_only_after_it() {
        let root = Root::new("held");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let holds = [history.hold(1), history.hold(1)];
        let late = 30 * DAY_MS + 2;
        history.add(late, "b.png", SIZE, &png()).unwrap();
        assert!(history.items()[0].file.exists());
        assert_eq!(history.items().len(), 2);
        let [first, second] = holds;
        drop(first);
        history.set_retention(30, late);
        assert_eq!(history.items().len(), 2, "still in use elsewhere");
        drop(second);
        history.set_retention(30, late);
        assert_eq!(history.items().len(), 1);
        assert!(!root.0.join("1").exists());
    }
}
