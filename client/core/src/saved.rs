//! Save: the file of a capture in the folder of the person. Only a press writes there, and it
//! replaces nothing but what the last one wrote.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::brand;
use crate::captures::Shell;
use crate::history::{Item, write_atomic};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Media {
    Picture,
    /// GIFs too.
    Video,
}

impl Media {
    pub fn of(file: &Path) -> Self {
        match file.extension().and_then(|kind| kind.to_str()) {
            Some("mp4" | "gif") => Self::Video,
            _ => Self::Picture,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    /// Ours in a folder of the system, made with the first file. A chosen one is never made: absent,
    /// its disk is away, and a folder in its place would hide the files.
    pub default: bool,
}

/// A file as we wrote it: with other contents it is of the person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    path: PathBuf,
    size: u64,
    sha256: String,
}

impl Saved {
    fn read(path: PathBuf, file: &Path) -> io::Result<Self> {
        Self::of(path, File::open(file)?)
    }

    fn of(path: PathBuf, mut contents: impl io::Read) -> io::Result<Self> {
        let mut hash = Sha256::new();
        let size = io::copy(&mut contents, &mut hash)?;
        let sha256 = format!("{:x}", hash.finalize());
        Ok(Self { path, size, sha256 })
    }

    /// `false`: changed, moved or deleted by the person, or its disk is away.
    fn is_ours(&self) -> io::Result<bool> {
        match fs::symlink_metadata(&self.path) {
            Ok(there) if there.is_file() && there.len() == self.size => {
                let there = Self::read(self.path.clone(), &self.path).map_err(in_use)?;
                Ok(there == *self)
            }
            Ok(_) => Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// A new name in `folder`: nobody else has it.
fn temporary(folder: &Path) -> io::Result<PathBuf> {
    let id = getrandom::u64().map_err(io::Error::other)?;
    Ok(folder.join(format!(".{}-{id:016x}.tmp", env!("APP_FOLDER"))))
}

/// ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION have no kind of their own.
fn in_use(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(32 | 33) => ErrorKind::ResourceBusy.into(),
        _ => error,
    }
}

/// Another program often lets go of a file in a moment.
fn patiently<T>(mut act: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..5 {
        match act() {
            Err(error) if error.kind() == ErrorKind::ResourceBusy => {
                thread::sleep(Duration::from_millis(if cfg!(test) { 1 } else { 300 }));
            }
            done => return done,
        }
    }
    act()
}

/// Puts `temp`, which is in the same folder, in the place of `last`.
fn replace(temp: &Path, last: &Saved) -> io::Result<()> {
    patiently(|| {
        if !last.is_ours()? {
            return Err(ErrorKind::AlreadyExists.into());
        }
        fs::rename(temp, &last.path).map_err(|error| match error.kind() {
            // The folder takes files: it is this one.
            ErrorKind::PermissionDenied => ErrorKind::ResourceBusy.into(),
            _ => in_use(error),
        })
    })
}

fn numbered(file: &Path, number: u32) -> PathBuf {
    let name = Path::new(file.file_name().unwrap_or_default());
    if number == 1 {
        return name.into();
    }
    let mut numbered = name.file_stem().unwrap_or_default().to_os_string();
    numbered.push(format!(" {number}"));
    if let Some(extension) = name.extension() {
        numbered.push(".");
        numbered.push(extension);
    }
    numbered.into()
}

/// `export.json` beside `meta.json`.
#[derive(Serialize, Deserialize)]
struct Export {
    /// The output revision in `file`.
    rev: u64,
    file: Saved,
}

const EXPORT: &str = "export.json";

/// Of what `item` shows, unless the person has changed, moved or deleted it.
pub(crate) fn current(item: &Item) -> Option<PathBuf> {
    let last = last(item.directory()?).ok()??;
    (last.rev == item.meta.output_rev).then_some(last.file.path)
}

/// `None`: there is none of ours.
fn last(item: &Path) -> io::Result<Option<Export>> {
    let bytes = fs::read(item.join(EXPORT)).ok();
    let last = bytes.and_then(|bytes| serde_json::from_slice::<Export>(&bytes).ok());
    match last {
        Some(last) if patiently(|| last.file.is_ours())? => Ok(Some(last)),
        _ => Ok(None),
    }
}

/// `snapshot` is `<item>/<folder>/<name>`, of the output revision `rev`. Their disk may be slow: not
/// on the main thread.
pub(crate) fn save<S: Shell>(
    snapshot: &Path,
    rev: u64,
    folder: Option<Folder>,
) -> io::Result<PathBuf> {
    let item = snapshot.ancestors().nth(2).ok_or(ErrorKind::NotFound)?;
    let last = last(item)?;
    if let Some(last) = &last
        && last.rev >= rev
    {
        return Ok(last.file.path.clone());
    }
    let path = match &last {
        Some(last) => last.file.path.clone(),
        None => new_name(&folder.ok_or(ErrorKind::NotFound)?, snapshot)?,
    };
    let temp = temporary(path.parent().unwrap_or(&path))?;
    let file = Saved::read(path, snapshot)?;
    let write = || {
        // A clone on APFS.
        fs::copy(snapshot, &temp)?;
        // Windows flushes only a writable handle.
        File::options().write(true).open(&temp)?.sync_all()?;
        match &last {
            Some(last) => replace(&temp, &last.file),
            None => S::publish(&temp, &file.path),
        }
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;
    let path = file.path.clone();
    // Not noted, the file is of the person: the next Save makes another.
    let note = serde_json::to_vec(&Export { rev, file })?;
    let _ = write_atomic(&item.join(EXPORT), &note);
    Ok(path)
}

fn new_name(folder: &Folder, file: &Path) -> io::Result<PathBuf> {
    if folder.default && !folder.path.is_dir() {
        fs::create_dir(&folder.path)?;
    }
    if !folder.path.is_dir() {
        return Err(ErrorKind::NotFound.into());
    }
    let names = (1..).map(|number| folder.path.join(numbered(file, number)));
    let mut free = names.filter(|path| fs::symlink_metadata(path).is_err());
    Ok(free.next().expect("endless"))
}

/// Whether files can be written there. The system may ask the user.
pub fn try_out(folder: &Path) -> io::Result<()> {
    let temp = temporary(folder)?;
    File::create_new(&temp)?;
    fs::remove_file(temp)
}

/// The settings do not help.
pub const IN_USE: &str = "Not saved: file in use";

pub fn why_not(error: &io::Error) -> &'static str {
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "Not saved: disk full",
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            "Not saved: no access to folder"
        }
        ErrorKind::ResourceBusy => IN_USE,
        ErrorKind::NotFound | ErrorKind::NotADirectory => "Not saved: folder not found",
        _ => "Not saved",
    }
}

pub fn default_in(media: &Path) -> PathBuf {
    media.join(brand::NAME)
}

pub fn shown(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_in_use_is_tried_again() {
        let mut tries = 0;
        let mut act = |busy| {
            tries = 0;
            patiently(|| {
                tries += 1;
                let error = io::Error::from_raw_os_error(32);
                if tries > busy {
                    Ok(tries)
                } else {
                    Err(in_use(error))
                }
            })
        };
        assert_eq!(act(2).unwrap(), 3);
        assert_eq!(why_not(&act(9).unwrap_err()), IN_USE);
    }
}
