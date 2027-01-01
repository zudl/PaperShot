use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::cloud::{List, Row};
use crate::document::Document;
use crate::editor::trim::Range;
use crate::geometry::PixelSize;
use crate::recorder;
use crate::upload::{Save, Upload};

pub mod writer;

/// `history/<id>/meta.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    /// A higher one is of a newer version, which can have what this one does not know: shown, never
    /// written, never expired.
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
    /// Revision the current output file was rendered from.
    #[serde(default)]
    pub output_rev: u64,
    #[serde(default)]
    pub uploads: Vec<Upload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<Range>,
    /// Its time never ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Given by the user, without the extension; the file here keeps its own. Older versions drop it.
    #[serde(
        default,
        deserialize_with = "text",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
}

/// Anything else is no reason to lose the rest.
fn text<'de, D: Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
    Ok(Value::deserialize(from)?.as_str().map(Into::into))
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
            output_rev: 0,
            uploads: Vec::new(),
            trim: None,
            keep: false,
            name: None,
        }
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let value: Value = serde_json::from_slice(&fs::read(path)?)?;
        let format = value.get("format").and_then(Value::as_u64);
        let mut meta = match format {
            Some(format) if format > FORMAT.into() => Self::of_newer(&value),
            _ => serde_json::from_value(value)?,
        };
        let folder = path.parent().and_then(Path::file_name);
        let id = folder.and_then(|name| name.to_str()?.parse().ok());
        meta.created_at = id.unwrap_or_default();
        Ok(meta)
    }

    /// What can be understood of it.
    fn of_newer(value: &Value) -> Self {
        fn field<T: DeserializeOwned>(value: &Value, name: &str) -> Option<T> {
            T::deserialize(value.get(name)?).ok()
        }
        let uploads = value.get("uploads").and_then(Value::as_array);
        let uploads = uploads.into_iter().flatten();
        let trim = value.get("trim").filter(|trim| !trim.is_null());
        Self {
            format: FORMAT + 1,
            captured_at: field(value, "uploadedAt"),
            updated_at: field(value, "updatedAt"),
            rev: field(value, "rev").unwrap_or_default(),
            output_rev: field(value, "outputRev").unwrap_or_default(),
            uploads: uploads
                .filter_map(|upload| Upload::deserialize(upload).ok())
                .collect(),
            // It says where the output is.
            trim: trim.map(|trim| Range::deserialize(trim).unwrap_or(Range { start: 0, end: 0 })),
            keep: field(value, "keep").unwrap_or_default(),
            name: field(value, "name"),
            ..Self::new(0, field(value, "size").unwrap_or_default())
        }
    }

    /// The earliest date known.
    pub fn captured(&self) -> u64 {
        self.captured_at.unwrap_or(self.created_at)
    }

    pub fn is_newer(&self) -> bool {
        self.format > FORMAT
    }

    fn may_change(&self) -> io::Result<()> {
        if self.is_newer() {
            return Err(io::Error::other(NEWER));
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        self.may_change()?;
        write_atomic(path, &serde_json::to_vec(self)?)
    }
}

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// A link that ends sooner is no copy to rely on.
pub(crate) const SAFE_MS: u64 = 7 * DAY_MS;
/// Of `meta.json`.
const FORMAT: u32 = 1;
pub(crate) const NEWER: &str = concat!(
    "This capture was created by a newer version of ",
    env!("APP_NAME"),
    ". Update ",
    env!("APP_NAME"),
    " to edit it."
);
const META: &str = "meta.json";
const ORIGINAL: &str = "original.png";
/// Of what a recovery sets aside.
const KEPT: &str = "kept";
pub(crate) const DELETED: &str = ".deleted-";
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
    // The history has a file of this name.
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

/// The name on the screen when an output was asked for: it goes out under this one or not at all.
#[derive(Clone, Debug, Default)]
pub struct Label {
    pub name: String,
    refused: Arc<AtomicBool>,
}

impl Label {
    pub fn new(name: String) -> Self {
        Self {
            name,
            ..Self::default()
        }
    }

    /// It was not stored.
    pub fn refuse(&self) {
        self.refused.store(true, Ordering::Release);
    }

    pub fn is_refused(&self) -> bool {
        self.refused.load(Ordering::Acquire)
    }

    pub(crate) fn hand_out(&self, item: &Item) -> io::Result<Option<PathBuf>> {
        let given = (!self.is_refused()).then(|| item.snapshot_as(&self.name));
        given.transpose()
    }
}

impl PartialEq for Label {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// The current output. Stale while `meta.rev != meta.output_rev`: not to be copied, dragged or
    /// uploaded.
    pub output: PathBuf,
    pub meta: Meta,
}

impl Item {
    /// The last edit, never an upload; without one the creation.
    pub fn updated(&self) -> u64 {
        // Edited by a version that did not store when.
        let written = || {
            let file = fs::metadata(&self.output).ok()?;
            let at = file.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            Some(at.as_millis() as u64)
        };
        let edited = || (self.meta.rev > 0).then(written).flatten();
        let updated = self.meta.updated_at.or_else(edited);
        updated.unwrap_or_else(|| self.meta.captured())
    }

    /// What the user calls it: the name of every file it gives away, without the extension.
    pub fn name(&self) -> String {
        self.name_for(self.meta.name.as_deref().unwrap_or_default())
    }

    /// Of `typed`. Nothing: that of its file.
    pub(crate) fn name_for(&self, typed: &str) -> String {
        let given = safe_stem(typed);
        if given.is_empty() {
            let own = self.output.file_stem().unwrap_or_default();
            return own.to_string_lossy().into_owned();
        }
        given
    }

    pub(crate) fn kind(&self) -> Cow<'_, str> {
        self.output
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
    }

    pub(crate) fn directory(&self) -> Option<&Path> {
        let parent = self.output.parent()?;
        if self.meta.trim.is_some() {
            parent.parent()
        } else {
            Some(parent)
        }
    }

    pub fn reusable_upload(&self, account: &str, server: &str, now: u64) -> Option<&Upload> {
        if self.meta.rev != self.meta.output_rev {
            return None;
        }
        self.meta.uploads.iter().rev().find(|upload| {
            upload.account == account
                && upload.server == server
                && upload.output_rev == self.meta.output_rev
                && upload.expires_at > now
        })
    }

    /// The original has more pixels, and nothing else.
    fn is_only_smaller(&self) -> bool {
        let Meta { document, size, .. } = &self.meta;
        document.output_size.is_some_and(|output| {
            let resized = Document {
                output_size: document.output_size,
                ..Document::default()
            };
            *document == resized && output.width <= size.width && output.height <= size.height
        })
    }

    /// The links of what it shows now that end after `until`, by the clock of the server; none if
    /// there is something here that never got there.
    pub(crate) fn online(&self, until: u64) -> impl Iterator<Item = &Upload> {
        let whole = !self.meta.is_newer()
            && self.meta.rev == self.meta.output_rev
            && self.meta.trim.is_none()
            && (!self.original().exists() || self.is_only_smaller())
            && !self.original().with_extension(KEPT).exists();
        self.meta.uploads.iter().filter(move |link| {
            whole && link.output_rev == self.meta.output_rev && link.expires_at > until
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
                    row.expires_at > until && hash(&self.output).is_ok_and(|own| own == row.sha256)
                })
        })
    }

    /// The capture before edits; exists once it was edited.
    fn original(&self) -> PathBuf {
        self.output.with_file_name(ORIGINAL)
    }

    /// Of the output, and of what it was made from when that is another file.
    pub fn bytes(&self) -> (u64, u64) {
        let size = |file: &Path| fs::metadata(file).map_or(0, |file| file.len());
        let source = self.source();
        let undo = if source == self.output {
            0
        } else {
            size(&source)
        };
        (size(&self.output), undo)
    }

    /// What `meta.document` was drawn on.
    pub fn source(&self) -> PathBuf {
        if self.meta.trim.is_some()
            && let Some(dir) = self.directory()
        {
            return dir.join(self.output.file_name().unwrap_or_default());
        }
        let original = self.original();
        if original.exists() {
            original
        } else {
            self.output.clone()
        }
    }

    /// A file for other applications, which may read it long after later edits have replaced
    /// `output`: this revision of it, `<item>/<rev>/<name>`. Never the only one: they may move it.
    pub fn snapshot(&self) -> io::Result<PathBuf> {
        self.snapshot_as(&self.name())
    }

    fn snapshot_as(&self, name: &str) -> io::Result<PathBuf> {
        let rev = self.meta.output_rev;
        let dir = if self.meta.trim.is_some() {
            // The cut itself is in the one without.
            format!("{rev}-shared")
        } else {
            rev.to_string()
        };
        let item = self.directory().ok_or(io::ErrorKind::InvalidInput)?;
        let dir = item.join(dir);
        let file = dir.join(format!("{name}.{}", self.kind()));
        if !file.exists() {
            fs::create_dir_all(&dir)?;
            fs::hard_link(&self.output, &file)?;
        }
        Ok(file)
    }

    /// The document goes first: from then on a start renders the output again, so a redaction is
    /// never lost while the old output stays.
    fn replace(&mut self, document: Document, contents: &[u8], at: u64) -> io::Result<()> {
        let path = self.output.with_file_name(META);
        let mut meta = Meta {
            document,
            rev: self.meta.rev + 1,
            updated_at: Some(at),
            ..self.meta.clone()
        };
        meta.save(&path)?;
        self.meta = meta.clone();
        write_atomic(&self.output, contents)?;
        meta.output_rev = meta.rev;
        meta.save(&path)?;
        self.meta = meta;
        Ok(())
    }

    /// Of the metadata alone.
    fn change(&mut self, meta: Meta) -> io::Result<()> {
        let dir = self.directory().ok_or(io::ErrorKind::InvalidInput)?;
        meta.save(&dir.join(META))?;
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
            output: item.meta.output_rev,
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
    pub snapshot: PathBuf,
}

fn hash(file: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(file)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

type Trash = fn(&Path) -> io::Result<()>;

/// The `history` directory. Only the encode/write worker has one.
pub struct History {
    root: PathBuf,
    retention_days: u16,
    trash: Trash,
    held: Vec<(u64, Weak<()>)>,
    /// Oldest first.
    items: Vec<Item>,
}

impl History {
    /// Finishes what a killed process left. `render` paints the output of a document over its
    /// original and returns the file contents. `recover` makes the file of an interrupted
    /// recording whole and returns its size; `InvalidData`: it has nothing to play, and goes.
    pub fn open(
        root: PathBuf,
        now: u64,
        retention_days: u16,
        trash: Trash,
        render: impl Fn(&Path, &Document) -> io::Result<Vec<u8>>,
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
            } else if let Ok(Some(item)) = load(&dir, &render, &recover) {
                items.push(item);
            }
        }
        items.sort_by_key(|item| item.meta.created_at);
        let mut history = Self {
            root,
            retention_days,
            trash,
            held: Vec::new(),
            items,
        };
        history.expire(now, None);
        Ok(history)
    }

    /// Takes in what came back from the Trash. `false`: nothing. Only whole ones, and nothing is
    /// repaired: a recording under way has a folder here too, without `meta.json`.
    pub fn look_again(&mut self) -> io::Result<bool> {
        let known: HashSet<_> = self.items.iter().map(|item| item.meta.created_at).collect();
        let before = self.items.len();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let id = entry.file_name().to_str().map(str::parse::<u64>);
            if matches!(id, Some(Ok(id)) if !known.contains(&id)) {
                self.items.extend(whole(&entry.path()));
            }
        }
        self.items.sort_by_key(|item| item.meta.created_at);
        Ok(self.items.len() > before)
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
        if !links.is_empty() && !before.is_newer() {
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

    pub fn upload_item(&mut self, id: u64) -> io::Result<Option<UploadItem>> {
        self.snapshot(id, None)
    }

    pub fn snapshot_revision(&mut self, revision: Revision) -> io::Result<Option<UploadItem>> {
        self.snapshot(revision.item, Some(revision.output))
    }

    fn snapshot(&mut self, id: u64, revision: Option<u64>) -> io::Result<Option<UploadItem>> {
        let found = self
            .items
            .iter()
            .find(|item| id == item.meta.created_at)
            .filter(|item| {
                item.meta.rev == item.meta.output_rev
                    && revision.is_none_or(|rev| rev == item.meta.output_rev)
            });
        let Some(item) = found.cloned() else {
            return Ok(None);
        };
        let snapshot = item.snapshot()?;
        let hold = self.hold(item.meta.created_at);
        Ok(Some(UploadItem {
            item,
            hold,
            snapshot,
        }))
    }

    pub fn save_upload(&mut self, save: Save) -> io::Result<bool> {
        let Some(directory) = save.output.parent().and_then(Path::parent) else {
            return Ok(false);
        };
        let Some(item) = self
            .items
            .iter_mut()
            .find(|item| item.directory() == Some(directory))
        else {
            return Ok(false);
        };
        let metadata = directory.join(META);
        let mut meta = item.meta.clone();
        if !save.apply(&mut meta) {
            return Ok(false);
        }
        meta.save(&metadata)?;
        item.meta = meta;
        Ok(true)
    }

    /// `None` for `label`: nobody asked for a file.
    pub(crate) fn hand_out(
        &mut self,
        item: &Item,
        label: Option<&Label>,
    ) -> io::Result<Option<(PathBuf, Hold)>> {
        let file = label.map(|label| label.hand_out(item)).transpose()?;
        let held = |file| (file, self.hold(item.meta.created_at));
        Ok(file.flatten().map(held))
    }

    /// The items that had one of `gone`.
    pub fn forget_links(&mut self, gone: &[Upload]) -> io::Result<Vec<u64>> {
        let mut changed = Vec::new();
        for item in &mut self.items {
            let mut meta = item.meta.clone();
            meta.uploads
                .retain(|link| !gone.iter().any(|one| one.is(link)));
            if meta.is_newer() || meta.uploads.len() == item.meta.uploads.len() {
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
            if uploads != item.meta.uploads && !item.meta.is_newer() {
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
        let output = dir.join(name);
        let meta = Meta {
            captured_at: Some(row.captured()),
            updated_at: Some(row.updated()),
            uploads: link.into_iter().collect(),
            ..Meta::new(created_at, size)
        };
        fs::create_dir(&dir)?;
        // First what it is: without its link it would be uploaded or downloaded a second time.
        let written = meta.save(&dir.join(META));
        if let Err(error) = written.and_then(|()| fs::rename(file, &output)) {
            let _ = fs::remove_dir_all(&dir);
            return Err(error);
        }
        self.items.push(Item { output, meta });
        Ok(())
    }

    /// When its time here ends. `None`: never.
    pub fn due(&self, item: &Item) -> Option<u64> {
        let time = u64::from(self.retention_days) * DAY_MS;
        (!item.meta.keep && !item.meta.is_newer())
            .then(|| item.meta.created_at.saturating_add(time))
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
            let (output, source) = (&item.output, item.source());
            let source = Some(&source).filter(|source| *source != output);
            let files = [output].into_iter().chain(source);
            let bytes: u64 = files
                .filter_map(|file| fs::metadata(file).ok())
                .map(|file| file.len())
                .sum();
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

    /// Not an edit: links and dates stay.
    pub fn rename(&mut self, id: u64, name: &str) -> io::Result<&Item> {
        let mut items = self.items.iter_mut();
        let item = items
            .find(|item| item.meta.created_at == id)
            .ok_or(io::ErrorKind::NotFound)?;
        let meta = Meta {
            name: (name != item.name_for("")).then(|| name.into()),
            ..item.meta.clone()
        };
        item.change(meta)?;
        Ok(item)
    }

    /// `name` is the file name of the output, `created_at` is epoch ms.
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
        let output = dir.join(name);
        write_atomic(&output, contents)?;
        let meta = Meta::new(created_at, size);
        meta.save(&dir.join(META))?;
        self.items.push(Item { output, meta });
        Ok(())
    }

    /// A recording: `output` is already in the directory named after `created_at`.
    pub fn adopt(
        &mut self,
        created_at: u64,
        output: PathBuf,
        size: PixelSize,
    ) -> io::Result<&Item> {
        self.expire(created_at, None);
        let meta = Meta::new(created_at, size);
        meta.save(&output.with_file_name(META))?;
        // Screenshots taken during the recording are newer.
        let newer = |item: &Item| item.meta.created_at <= created_at;
        let at = self.items.partition_point(newer);
        self.items.insert(at, Item { output, meta });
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
        write_atomic(&dir.join(ORIGINAL), original)?;
        let mut item = Item {
            output: dir.join(name),
            meta: Meta::new(created_at, size),
        };
        item.replace(document, contents, created_at)?;
        self.items.push(item);
        Ok(())
    }

    pub fn edit(
        &mut self,
        created_at: u64,
        document: Document,
        contents: &[u8],
    ) -> io::Result<&Item> {
        let mut items = self.items.iter_mut();
        let item = items
            .find(|item| item.meta.created_at == created_at)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "This capture is no longer in the Library.",
                )
            })?;
        item.meta.may_change()?;
        let original = item.original();
        if !original.exists() {
            write_atomic(&original, &fs::read(&item.output)?)?;
        }
        item.replace(document, contents, now())?;
        Ok(item)
    }

    /// The item when its output already shows `document`.
    pub fn unchanged(&self, created_at: u64, document: &Document) -> Option<&Item> {
        let mut items = self.items.iter();
        let item = items.find(|item| item.meta.created_at == created_at)?;
        let current = item.meta.rev == item.meta.output_rev && item.meta.document == *document;
        current.then_some(item)
    }

    pub fn trim(
        &mut self,
        id: u64,
        range: Option<Range>,
        rendered: Option<&Path>,
    ) -> io::Result<&Item> {
        let item = self
            .items
            .iter_mut()
            .find(|item| item.meta.created_at == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The recording expired."))?;
        item.meta.may_change()?;
        let original = item.source();
        let kind = original.extension().and_then(|kind| kind.to_str());
        if !matches!(kind, Some("gif" | "mp4")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "This item is not a recording.",
            ));
        }
        if item.meta.trim == range {
            return Ok(item);
        }
        let mut meta = item.meta.clone();
        meta.rev += 1;
        meta.output_rev = meta.rev;
        meta.trim = range;
        meta.updated_at = Some(now());
        let dir = original.with_file_name(meta.rev.to_string());
        // An interrupted export may have used this revision before metadata selected it.
        match fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let commit = || -> io::Result<PathBuf> {
            let output = if let Some(range) = range {
                let staged = rendered
                    .filter(|_| range.start < range.end)
                    .ok_or_else(|| io::Error::other("The trim export is missing."))?;
                fs::create_dir(&dir)?;
                let output = dir.join(original.file_name().unwrap_or_default());
                fs::rename(staged, &output)?;
                #[cfg(test)]
                tests::written();
                output
            } else {
                original.clone()
            };
            meta.save(&original.with_file_name(META))?;
            Ok(output)
        };
        let output = commit().inspect_err(|_| {
            let _ = fs::remove_dir_all(&dir);
        })?;
        let before = std::mem::replace(item, Item { output, meta });
        // What was given away of it has a link of its own.
        if before.meta.trim.is_some()
            && let Some(dir) = before.output.parent()
        {
            let _ = fs::remove_dir_all(dir);
        }
        Ok(item)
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
            if !due || held || item.meta.keep || item.meta.is_newer() {
                return true;
            }
            // What is refused is tried again.
            remove(item, list, self.trash, now).is_err()
        });
    }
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
    let dir = item.directory().ok_or(io::ErrorKind::InvalidInput)?;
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
    match trash(item.directory().ok_or(io::ErrorKind::InvalidInput)?) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// `None`: the next start has something to do here, or it is still being written.
fn whole(dir: &Path) -> Option<Item> {
    let meta = Meta::load(&dir.join(META)).ok()?;
    let mut files = fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path());
    let mut output = files.find(|path| {
        let kind = path.extension().and_then(|kind| kind.to_str());
        kind.is_some_and(|kind| MEDIA.contains(&kind))
            && path.file_stem().is_some_and(|stem| stem != "original")
    })?;
    if meta.trim.is_some() {
        output = dir
            .join(meta.output_rev.to_string())
            .join(output.file_name()?);
    }
    (meta.rev == meta.output_rev && output.is_file()).then_some(Item { output, meta })
}

/// `None`: nothing to show in this directory.
fn load(
    dir: &Path,
    render: impl Fn(&Path, &Document) -> io::Result<Vec<u8>>,
    recover: impl Fn(&Path) -> io::Result<PixelSize>,
) -> io::Result<Option<Item>> {
    let mut output = None;
    let mut original = None;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let extension = path.extension().and_then(|extension| extension.to_str());
        if extension == Some("tmp") {
            fs::remove_file(&path)?;
        } else if extension.is_some_and(|extension| MEDIA.contains(&extension)) {
            let is_original = path.file_stem().is_some_and(|stem| stem == "original");
            *(if is_original {
                &mut original
            } else {
                &mut output
            }) = Some(path);
        }
    }
    let path = dir.join(META);
    // Unreadable is like absent: made again from the files.
    let known = match Meta::load(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound || is_damaged(&error) => None,
        known => Some(known?),
    };
    let output = match (output, &original) {
        (Some(output), _) => output,
        // Killed before the first output of a capture annotated at once.
        (None, Some(_)) if known.is_some() => {
            let id = dir.file_name().unwrap_or_default().to_string_lossy();
            dir.join(format!("{id}.png"))
        }
        (None, Some(_)) if path.exists() => {
            // Its marks are lost, and one of them can have hidden something.
            return Err(io::ErrorKind::InvalidData.into());
        }
        (None, Some(original)) => {
            fs::remove_file(original)?;
            let _ = fs::remove_dir(dir);
            return Ok(None);
        }
        (None, None) => {
            // A download that did not come to its file.
            if fs::read_dir(dir)?.count() == 1 && known.is_some_and(|meta| !meta.is_newer()) {
                fs::remove_file(&path)?;
            }
            let _ = fs::remove_dir(dir);
            return Ok(None);
        }
    };
    let mut meta = if let Some(meta) = known {
        meta
    } else {
        // A folder of a revision can hold what a redaction has hidden since.
        let rev = first_free(dir)?;
        let is_png = output.extension().is_some_and(|kind| kind == "png");
        if !is_png && rev > 1 {
            // It was trimmed, and which cut was the last is lost: the whole take is not for others.
            return Err(io::ErrorKind::InvalidData.into());
        }
        if path.exists() {
            fs::rename(&path, path.with_extension(KEPT))?;
        }
        if let Some(original) = original.take() {
            // The marks between it and the output are lost: it is no longer what the output shows,
            // and can have what a redaction hides. It stays in the folder, under a name nobody opens.
            fs::rename(&original, original.with_extension(KEPT))?;
        }
        // Before the recovery: it writes the file again.
        let modified = fs::metadata(&output)?.modified()?;
        let modified = modified.duration_since(UNIX_EPOCH).unwrap_or_default();
        let id = dir.file_name().and_then(|name| name.to_str()?.parse().ok());
        let size = if is_png {
            let Some(size) = png_size(&output)? else {
                return Ok(None);
            };
            size
        } else {
            match recover(&output) {
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    // Killed before the first picture was in the file.
                    fs::remove_file(&output)?;
                    let _ = fs::remove_dir(dir);
                    return Ok(None);
                }
                size => size?,
            }
        };
        let created_at = id.unwrap_or(modified.as_millis() as u64);
        let meta = Meta {
            rev,
            output_rev: rev,
            ..Meta::new(created_at, size)
        };
        meta.save(&path)?;
        meta
    };
    if meta.trim.is_some() {
        let output = dir
            .join(meta.output_rev.to_string())
            .join(output.file_name().unwrap_or_default());
        if !output.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "The trimmed recording is missing.",
            ));
        }
        return Ok(Some(Item { output, meta }));
    }
    if meta.rev != meta.output_rev
        && !meta.is_newer()
        && let Some(original) = original
        && let Ok(contents) = render(&original, &meta.document)
    {
        write_atomic(&output, &contents)?;
        meta.output_rev = meta.rev;
        meta.save(&path)?;
    }
    Ok(Some(Item { output, meta }))
}

/// Above every revision with a folder in `dir`.
fn first_free(dir: &Path) -> io::Result<u64> {
    let mut free = 0;
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let name = name.to_str().unwrap_or_default();
        let rev = name.strip_suffix("-shared").unwrap_or(name).parse::<u64>();
        free = free.max(rev.map_or(0, |rev| rev.saturating_add(1)));
    }
    Ok(free)
}

/// What serde says of text that is not the format.
fn is_damaged(error: &io::Error) -> bool {
    let kinds = [io::ErrorKind::InvalidData, io::ErrorKind::UnexpectedEof];
    kinds.contains(&error.kind())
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
    let mut file = File::create(&temp)?;
    file.write_all(bytes)?;
    // Without the sync a power loss can keep the rename and lose the bytes.
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)?;
    #[cfg(test)]
    tests::written();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::Value;

    use super::*;
    use crate::document::{Annotation, PALETTE, Shape, Style};
    use crate::geometry::Point;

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
            let render = |original: &Path, _: &Document| {
                let mut contents = fs::read(original)?;
                contents.extend_from_slice(b" rendered");
                Ok(contents)
            };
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
        assert_eq!(history.items()[0].output, finished);
        assert_eq!(root.open(3).items(), history.items());

        let (killed, broken, empty) = (dir("4"), dir("5"), dir("6"));
        fs::write(&empty, "empty").unwrap();
        fs::write(&killed, "playable").unwrap();
        fs::write(killed.with_extension("mp4.tmp"), "half").unwrap();
        fs::write(&broken, "in doubt").unwrap();
        let history = root.open(3);
        assert_eq!(history.items().len(), 3);
        assert_eq!(history.items()[2].output, killed);
        // The time of the recording, not of the recovery.
        assert_eq!(history.items()[2].meta.created_at, 4);
        assert!(!root.0.join("6").exists());
        assert_eq!(fs::read(&killed).unwrap(), b"whole");
        assert!(!killed.with_extension("mp4.tmp").exists() && broken.exists());
    }

    #[test]
    fn a_capture_of_a_newer_version_is_shown_and_never_written_or_expired() {
        let root = Root::new("newer");
        root.open(1).add(1, "a.png", SIZE, &png()).unwrap();
        let file = root.0.join("1").join(META);
        let newer = br#"{"format":2,"size":{"width":2,"height":1},"rev":1,"outputRev":1,
            "document":{"annotations":[{"shape":{"kind":"hologram"}}]},"uploads":[{"serverKey":"s",
            "accountId":"a","publicId":"gone1234","url":"","outputRev":1,"expiresAt":9,
            "more":1},{"form":"unknown"}],"unknown":{}}"#;
        fs::write(&file, newer).unwrap();
        let late = 400 * DAY_MS;
        let mut history = root.open(late);
        assert_eq!(history.items()[0].meta.uploads.len(), 1);
        assert!(history.keep(&[1], true).is_err());
        assert!(history.edit(1, document(1), &png()).is_err());
        let known = history.public_ids();
        history.sync(&cloud(late, &[]), &known, late).unwrap();
        let link = history.items()[0].meta.uploads.clone();
        history.forget_links(&link).unwrap();
        assert_eq!(history.items().len(), 1);
        assert_eq!(fs::read(&file).unwrap(), newer);
        assert!(!root.0.join("1").join(ORIGINAL).exists());
    }

    #[test]
    fn damaged_metadata_is_made_again_and_what_a_mark_hid_is_not_shown() {
        for damaged in ["", "{\"format\":1,", "{\"format\":1}"] {
            let root = Root::new("damaged");
            let mut history = root.open(1);
            history.add(1, "a.png", SIZE, &png()).unwrap();
            history.edit(1, document(1), &png()).unwrap();
            let dir = root.0.join("1");
            fs::write(dir.join(META), damaged).unwrap();
            let history = root.open(1);
            let item = &history.items()[0];
            assert_eq!(item.source(), dir.join("a.png"));
            assert!(!dir.join(ORIGINAL).exists() && dir.join("original.kept").exists());
            assert_eq!(Meta::load(&dir.join(META)).unwrap(), item.meta);
            assert_eq!(fs::read_to_string(dir.join("meta.kept")).unwrap(), damaged);
        }
        // A download that was killed before its file was there.
        let root = Root::new("unfinished");
        let dir = root.0.join("5");
        fs::create_dir_all(&dir).unwrap();
        Meta::new(5, SIZE).save(&dir.join(META)).unwrap();
        assert!(root.open(1).items().is_empty() && !dir.exists());
    }

    #[test]
    fn an_output_older_than_its_document_is_rendered_again() {
        let root = Root::new("rerender");
        root.open(1).add(1, "a.png", SIZE, &png()).unwrap();
        let dir = root.0.join("1");
        fs::write(dir.join("original.png"), "original").unwrap();
        let mut meta = Meta::load(&dir.join(META)).unwrap();
        meta.rev = 2;
        meta.save(&dir.join(META)).unwrap();

        let history = root.open(1);
        assert_eq!(history.items()[0].output, dir.join("a.png"));
        assert_eq!(fs::read(dir.join("a.png")).unwrap(), b"original rendered");
        assert_eq!(fs::read(dir.join("original.png")).unwrap(), b"original");
        assert_eq!(Meta::load(&dir.join(META)).unwrap().output_rev, 2);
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
        assert!(copies.len() > 2);
        for (index, copy) in copies.into_iter().enumerate() {
            check(&Root(copy), index);
        }
    }

    #[test]
    fn a_kill_between_any_two_writes_of_an_edit_leaves_the_old_item_or_the_new_one() {
        let root = Root::new("kill-edit");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let rendered = [&png()[..], b" rendered"].concat();
        for steps in 1..3 {
            let write = || {
                history.edit(1, document(steps), &rendered).unwrap();
            };
            after_every_write(&root, write, |copy, index| {
                let history = copy.open(1);
                let [Item { output, meta }] = history.items() else {
                    panic!("one item after write {index}");
                };
                assert_eq!(meta.rev, meta.output_rev);
                let expected = if meta.document == Document::default() {
                    png()
                } else {
                    rendered.clone()
                };
                assert_eq!(fs::read(output).unwrap(), expected, "write {index}");
                let old_or_new = [steps - 1, steps].map(document);
                assert!(old_or_new.contains(&meta.document), "write {index}");
            });
        }
        let dir = root.0.join("1");
        assert_eq!(fs::read(dir.join(ORIGINAL)).unwrap(), png());
        assert_eq!(root.open(1).items(), history.items());
    }

    #[test]
    fn a_kill_while_an_annotated_capture_is_saved_never_leaves_its_original_as_the_output() {
        let root = Root::new("kill-annotated");
        let mut history = root.open(1);
        let rendered = [&png()[..], b" rendered"].concat();
        let write = || {
            history
                .add_edited(1, "a.png", SIZE, &png(), document(1), &rendered)
                .unwrap();
        };
        after_every_write(&root, write, |copy, index| {
            let history = copy.open(1);
            // Nothing says yet what to hide in the original.
            assert_eq!(history.items().len(), usize::from(index > 0));
            assert_eq!(copy.0.join("1").exists(), index > 0);
            for Item { output, meta } in history.items() {
                assert_eq!(meta.document, document(1), "write {index}");
                assert_eq!(fs::read(output).unwrap(), rendered, "write {index}");
            }
        });
    }

    #[test]
    fn a_file_given_away_keeps_its_revision_until_the_item_expires() {
        let root = Root::new("snapshot");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let redacted = [&png()[..], b" redacted"].concat();
        let item = history.edit(1, document(1), &redacted).unwrap();
        let file = item.snapshot().unwrap();
        assert_eq!(file.file_name(), item.output.file_name());
        history.edit(1, Document::default(), &png()).unwrap();
        assert_eq!(fs::read(&file).unwrap(), redacted);
        assert_eq!(root.open(1).items(), history.items());
        root.open(30 * DAY_MS + 2);
        assert!(!file.exists());
    }

    #[test]
    fn a_name_survives_edits_and_a_restart_and_leaves_links_and_dates() {
        let root = Root::new("rename");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let handed_out = history.items()[0].snapshot().unwrap();
        let before = history.items()[0].clone();
        let renamed = history.rename(1, "Orders").unwrap().clone();
        assert_eq!((&renamed.output, renamed.meta.rev), (&before.output, 0));
        assert_eq!(renamed.updated(), before.updated());
        assert!(renamed.snapshot().unwrap().ends_with("1/0/Orders.png"));
        assert!(handed_out.exists());

        history.edit(1, document(1), &png()).unwrap();
        let history = root.open(1);
        assert_eq!(history.items()[0].name(), "Orders");
        let mut history = history;
        assert_eq!(history.rename(1, "a").unwrap().name(), "a");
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
            (" .. ", "a.png"),
            (&long, &format!("{}.png", &long[..240])),
        ] {
            let item = history.rename(1, name).unwrap();
            let expected = root.0.join("1/0").join(file);
            assert_eq!(item.snapshot().unwrap(), expected);
            assert!(expected.is_file());
        }
    }

    #[test]
    fn a_rebuilt_capture_never_gives_out_what_was_there_before_a_redaction() {
        let root = Root::new("rebuilt");
        let mut history = root.open(1);
        history.add(1, "a.png", SIZE, &png()).unwrap();
        let before = history.items()[0].snapshot().unwrap();
        let redacted = [&png()[..], b" redacted"].concat();
        history.edit(1, document(1), &redacted).unwrap();
        let meta = root.0.join("1").join(META);
        let mut value: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        value["name"] = 5.into();
        fs::write(&meta, value.to_string()).unwrap();
        assert_eq!(
            root.open(1).items(),
            history.items(),
            "only the name is lost"
        );

        fs::write(&meta, "{").unwrap();
        let mut history = root.open(1);
        let given = history.upload_item(1).unwrap().unwrap().snapshot;
        assert_eq!(fs::read(given).unwrap(), redacted);
        assert_eq!(fs::read(before).unwrap(), png());
    }

    #[test]
    fn a_trimmed_recording_without_its_metadata_is_not_offered_whole() {
        let root = Root::new("rebuilt-trim");
        let mut history = root.open(1);
        for id in [1, 2] {
            history.add(id, "a.mp4", SIZE, b"playable").unwrap();
            history.upload_item(id).unwrap();
        }
        let temp = root.0.join("1/.trim-export.tmp");
        fs::write(&temp, b"trimmed").unwrap();
        let range = Range { start: 5, end: 15 };
        history.trim(1, Some(range), Some(&temp)).unwrap();
        for id in ["1", "2"] {
            fs::write(root.0.join(id).join(META), "{").unwrap();
        }
        let history = root.open(1);
        let ids: Vec<_> = history
            .items()
            .iter()
            .map(|item| item.meta.created_at)
            .collect();
        assert_eq!(ids, [2], "never trimmed");
        assert_eq!(fs::read(root.0.join("1/a.mp4")).unwrap(), b"playable");
        assert_eq!(fs::read(root.0.join("1/1/a.mp4")).unwrap(), b"trimmed");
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
        let snapshot = history.snapshot_revision(revision).unwrap().unwrap();
        let destination = root.trash().join("1");
        history.delete(1).unwrap();
        history.delete(1).unwrap();
        assert!(!snapshot.snapshot.exists());
        assert!(history.snapshot_revision(revision).unwrap().is_none());
        assert_eq!(fs::read(destination.join("a.mp4")).unwrap(), b"untrimmed");
        assert_eq!(fs::read(destination.join("1/a.mp4")).unwrap(), b"trimmed");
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
    fn a_trim_switches_the_output_as_one_revision_and_keeps_its_snapshot() {
        let root = Root::new("kill-trim");
        let mut history = root.open(1);
        history.add(1, "a.mp4", SIZE, b"untrimmed").unwrap();
        let range = Range { start: 5, end: 15 };
        WRITES.with(|writes| writes.replace(Some((root.0.clone(), Vec::new()))));
        let temp = root.0.join("1/.trim-export.tmp");
        fs::write(&temp, b"partial").unwrap();
        written();
        fs::write(&temp, b"trimmed").unwrap();
        let item = history.trim(1, Some(range), Some(&temp)).unwrap();
        let (_, copies) = WRITES.with(|writes| writes.take()).unwrap();
        assert_eq!(copies.len(), 3);
        for (index, copy) in copies.into_iter().enumerate() {
            let copy = Root(copy);
            let history = copy.open(1);
            let [item] = history.items() else {
                panic!("one item after write {index}")
            };
            let committed = index == 2;
            assert_eq!(item.meta.trim, committed.then_some(range));
            assert_eq!(item.meta.rev, u64::from(committed));
            assert_eq!(item.meta.output_rev, item.meta.rev);
            let expected: &[u8] = if committed { b"trimmed" } else { b"untrimmed" };
            assert_eq!(fs::read(&item.output).unwrap(), expected);
        }
        let file = item.snapshot().unwrap();
        let original = item.source();
        // As the Finder does with a file it was shown.
        fs::rename(&file, root.0.join("1/moved")).unwrap();
        assert_eq!(
            fs::read(&root.open(1).items()[0].output).unwrap(),
            b"trimmed"
        );
        assert_eq!(item.snapshot().unwrap(), file);
        let trimmed_rev = item.meta.output_rev;
        let save = || Save {
            output: file.clone(),
            upload: Upload {
                account: "test@example.test".into(),
                server: "https://example.test".into(),
                public_id: "trimmed".into(),
                url: "https://example.test/trimmed".into(),
                output_rev: trimmed_rev,
                expires_at: 0,
            },
        };
        assert!(history.save_upload(save()).unwrap());
        assert_eq!(root.open(1).items(), history.items());
        let failed_dir = root.0.join("1/2");
        let failed_output = failed_dir.join("a.mp4");
        let metadata_temp = root.0.join("1/meta.json.tmp");
        fs::create_dir(&metadata_temp).unwrap();
        let next = Range { start: 5, end: 10 };
        fs::write(&temp, b"failed").unwrap();
        assert!(history.trim(1, Some(next), Some(&temp)).is_err());
        fs::remove_dir(&metadata_temp).unwrap();
        assert!(!failed_output.exists());
        fs::create_dir_all(&failed_dir).unwrap();
        fs::write(&failed_output, b"killed").unwrap();
        let mut history = root.open(1);
        let hold = history.hold(1);
        history.trim(1, None, None).unwrap();
        assert!(!history.save_upload(save()).unwrap());
        assert_eq!(history.items()[0].output, original);
        assert_eq!(
            fs::read(history.items()[0].snapshot().unwrap()).unwrap(),
            b"untrimmed"
        );
        assert_eq!(root.open(1).items(), history.items());
        assert_eq!(fs::read(&original).unwrap(), b"untrimmed");
        assert_eq!(fs::read(&file).unwrap(), b"trimmed");
        let late = 30 * DAY_MS + 2;
        history.set_retention(30, late);
        assert!(file.exists() && original.exists());
        drop(hold);
        history.set_retention(30, late);
        assert!(!file.exists() && !original.exists());
    }

    #[test]
    fn only_a_whole_capture_that_came_back_is_taken_in_and_nothing_else_is_touched() {
        let root = Root::new("again");
        let mut history = root.open(3);
        for id in [1, 3] {
            history.add(id, "a.png", SIZE, b"picture").unwrap();
        }
        let item = history.items()[0].clone();
        history.delete(1).unwrap();
        assert!(!history.look_again().unwrap());

        // A recording under way, and one that is still on its way back.
        let running = root.0.join("2");
        fs::create_dir(&running).unwrap();
        fs::write(running.join("a.mp4"), "playable").unwrap();
        let coming = root.0.join("4");
        fs::create_dir(&coming).unwrap();
        item.meta.save(&coming.join(META)).unwrap();
        assert!(!history.look_again().unwrap());
        assert_eq!(fs::read(running.join("a.mp4")).unwrap(), b"playable");
        assert!(coming.join(META).exists());

        fs::rename(root.trash().join("1"), root.0.join("1")).unwrap();
        assert!(history.look_again().unwrap());
        assert_eq!(history.items()[0], item);
        assert_eq!(history.items().len(), 2);
        assert!(!history.look_again().unwrap());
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
        // The same, another file, ends soon, deleted on the web, with an original, not asked about,
        // and the same in fewer pixels than its original.
        for id in 1..=7 {
            history.add(id, "a.png", SIZE, png).unwrap();
        }
        let smaller = Document {
            output_size: Some(PixelSize {
                width: 1,
                height: 1,
            }),
            ..Document::default()
        };
        history.edit(7, smaller, png).unwrap();
        history.edit(5, document(1), png).unwrap();
        let known: HashSet<_> = (1..=5).chain([7]).map(|id| id.to_string()).collect();
        let list = cloud(
            late,
            &[
                ("1", png, safe),
                ("2", b"other", safe),
                ("3", png, safe - 2),
                ("5", png, safe),
                ("7", png, safe),
            ],
        );
        for item in &mut history.items {
            let id = item.meta.created_at.to_string();
            let link = Upload {
                account: "a".into(),
                server: "s".into(),
                public_id: id,
                url: String::new(),
                output_rev: item.meta.output_rev,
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
        assert!(!root.0.join("1").exists() && !root.0.join("7").exists());
    }

    #[test]
    fn what_a_recovery_set_aside_is_never_erased_edited_since_or_not() {
        let png = &png()[..];
        let (late, safe) = (30 * DAY_MS + 9, 31 * DAY_MS + 9 + SAFE_MS);
        let smaller = || Document {
            output_size: Some(PixelSize {
                width: 1,
                height: 1,
            }),
            ..Document::default()
        };
        for by_retention in [false, true] {
            let root = Root::new("aside");
            let mut history = root.open(1);
            for id in 1..=3 {
                history.add(id, "a.png", SIZE, png).unwrap();
            }
            for id in 1..=2 {
                history.edit(id, document(1), png).unwrap();
                fs::write(root.0.join(format!("{id}/{META}")), "").unwrap();
            }
            let mut history = root.open(1);
            for id in 2..=3 {
                history.edit(id, smaller(), png).unwrap();
            }
            for item in &mut history.items {
                item.meta.uploads.push(Upload {
                    account: "a".into(),
                    server: "s".into(),
                    public_id: item.meta.created_at.to_string(),
                    url: String::new(),
                    output_rev: item.meta.output_rev,
                    expires_at: safe,
                });
            }
            let rows = ["1", "2", "3"].map(|id| (id, png, safe));
            let list = cloud(late, &rows);
            if by_retention {
                history.expire(late, Some(&list));
            } else {
                let chosen: Vec<_> = history.items().iter().map(Revision::from).collect();
                let freed = history.free(&chosen, Some(&list), late);
                // The original too, as the question says.
                let erased = 2 * png.len() as u64;
                assert_eq!((freed.erased, freed.trashed), (erased, 2));
            }
            for id in ["1", "2"] {
                assert!(root.trash().join(id).join("original.kept").exists());
            }
            assert!(!root.trash().join("3").exists() && !root.0.join("3").exists());
        }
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
        assert!(history.items()[0].output.exists());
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
