//! Save As…: the file of a capture where the person wants it. Only that writes there.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::history::{Item, write_atomic};

/// Which folder of the system the first dialog begins in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// What the dialog asks for.
pub enum Wanted<'a> {
    /// A name and a folder for this one: its name is the first proposal, its extension is fixed.
    File(&'a Path),
    /// A folder for so many.
    Folder(usize),
}

impl Wanted<'_> {
    pub fn media(&self) -> Media {
        match self {
            Self::File(file) => Media::of(file),
            Self::Folder(_) => Media::Picture,
        }
    }
}

/// The answer to `Wanted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// `replaces`: it was there at the answer, so the dialog has asked.
    File { path: PathBuf, replaces: bool },
    /// Nothing there is replaced.
    Folder(PathBuf),
}

impl Target {
    /// Right after the answer to `Wanted::File`, for a file of the kind of `file`.
    pub fn file(path: PathBuf, file: &Path) -> Self {
        let kind = file.extension().unwrap_or_default();
        let own = path.extension();
        if own.is_some_and(|own| own.eq_ignore_ascii_case(kind)) {
            let replaces = fs::symlink_metadata(&path).is_ok();
            return Self::File { path, replaces };
        }
        // Under this name the dialog has asked nothing.
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".");
        name.push(kind);
        Self::File {
            path: path.with_file_name(name),
            replaces: false,
        }
    }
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
        let mut hash = Sha256::new();
        let size = io::copy(&mut File::open(file)?, &mut hash)?;
        let sha256 = format!("{:x}", hash.finalize());
        Ok(Self { path, size, sha256 })
    }

    /// `false`: changed, moved or deleted by the person, or its disk is away.
    fn is_ours(&self) -> bool {
        let there = fs::symlink_metadata(&self.path);
        there.is_ok_and(|there| there.is_file() && there.len() == self.size)
            && Self::read(self.path.clone(), &self.path).is_ok_and(|there| there == *self)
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

/// On Windows a scanner or an indexer holds a new file for a moment.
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

/// `export.json` beside `meta.json`: for showing the file again.
#[derive(Serialize, Deserialize)]
struct Export {
    /// The output revision in `file`.
    rev: u64,
    file: Saved,
}

const EXPORT: &str = "export.json";

/// Of what `item` shows, unless the person has changed, moved or deleted it.
pub(crate) fn current(item: &Item) -> Option<PathBuf> {
    let bytes = fs::read(item.directory()?.join(EXPORT)).ok()?;
    let last = serde_json::from_slice::<Export>(&bytes).ok()?;
    (last.rev == item.meta.output_rev && last.file.is_ours()).then_some(last.file.path)
}

/// `snapshot` is `<item>/<folder>/<name>`, of the output revision `rev`. Their disk may be slow: not
/// on the main thread.
pub(crate) fn save(snapshot: &Path, rev: u64, target: &Target) -> io::Result<PathBuf> {
    let item = snapshot.ancestors().nth(2).ok_or(ErrorKind::NotFound)?;
    let folder = match target {
        Target::File { path, .. } => path.parent().unwrap_or(path),
        Target::Folder(folder) => folder,
    };
    let temp = temporary(folder)?;
    let write = || {
        // A clone on APFS.
        fs::copy(snapshot, &temp)?;
        // Windows flushes only a writable handle.
        File::options().write(true).open(&temp)?.sync_all()?;
        match target {
            Target::File { path, replaces } => {
                if *replaces {
                    put(&temp, path)?;
                } else {
                    publish(&temp, path)?;
                }
                Ok(path.clone())
            }
            Target::Folder(folder) => {
                let mut names = (1..).map(|number| folder.join(numbered(snapshot, number)));
                loop {
                    let path = names.next().expect("endless");
                    match publish(&temp, &path) {
                        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                        done => return done.map(|()| path),
                    }
                }
            }
        }
    };
    let path = write().inspect_err(|_: &io::Error| {
        let _ = fs::remove_file(&temp);
    })?;
    // Not noted, it is only not found again.
    if let Ok(file) = Saved::read(path.clone(), snapshot)
        && let Ok(note) = serde_json::to_vec(&Export { rev, file })
    {
        let _ = write_atomic(&item.join(EXPORT), &note);
    }
    Ok(path)
}

/// Never over a file: the name is taken first, by an empty one of ours. A rename that replaces
/// nothing does not exist on every disk, this does.
fn publish(temp: &Path, path: &Path) -> io::Result<()> {
    File::create_new(path)?;
    put(temp, path).inspect_err(|_| {
        let _ = fs::remove_file(path);
    })
}

/// Puts `temp`, which is in the same folder, in the place of `path`.
fn put(temp: &Path, path: &Path) -> io::Result<()> {
    patiently(|| {
        fs::rename(temp, path).map_err(|error| match error.kind() {
            // The folder takes files: it is this one.
            ErrorKind::PermissionDenied => ErrorKind::ResourceBusy.into(),
            _ => in_use(error),
        })
    })
}

pub fn why_not(error: &io::Error) -> &'static str {
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "Copy not saved: disk full",
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            "Copy not saved: no folder access"
        }
        ErrorKind::AlreadyExists => "Copy not saved: file exists",
        ErrorKind::ResourceBusy => "Copy not saved: file in use",
        ErrorKind::NotFound | ErrorKind::NotADirectory => "Copy not saved: folder not found",
        _ => "Copy not saved",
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
        assert_eq!(why_not(&act(9).unwrap_err()), "Copy not saved: file in use");
    }
}
