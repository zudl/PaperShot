use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::OwnedMutexGuard;

use crate::app::{App, DAY, hex};
use crate::error::{Code, Error, NO_SPACE, NOT_FOUND, Result, refuse};
use crate::space::Space;
use crate::telemetry;
use crate::thumbnail;

pub const CHUNK_BYTES: u64 = 16 * 1024 * 1024;
pub const POSTER_BYTES: usize = 4 * 1024 * 1024;
/// Without a byte. Until then it holds its place in the space of the person.
const ABANDONED_AFTER: i64 = DAY / 24;
const TYPES: [&str; 3] = ["image/png", "image/gif", "video/mp4"];

pub struct Media {
    pub id: i64,
    pub public_id: String,
    pub account_id: i64,
    pub file_name: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub created_at: i64,
    pub captured_at: i64,
    pub uploaded_at: Option<i64>,
    pub expires_at: i64,
    /// Lowercase; None while the upload is in progress.
    pub sha256: Option<String>,
}

impl Media {
    /// For `SELECT * FROM media`.
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            public_id: row.get("public_id")?,
            account_id: row.get("account_id")?,
            file_name: row.get("file_name")?,
            content_type: row.get("content_type")?,
            size_bytes: row.get::<_, i64>("size_bytes")? as u64,
            created_at: row.get("created_at")?,
            captured_at: row.get("captured_at")?,
            uploaded_at: row.get("uploaded_at")?,
            expires_at: row.get("expires_at")?,
            sha256: row.get("sha256")?,
        })
    }
}

/// Every change of one item, the sweeper included, runs under the lock of its public id. The guard
/// travels into the blocking thread: a client that hangs up must not release it in the middle.
#[derive(Default)]
pub struct Locks(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

pub type Lock = OwnedMutexGuard<()>;

impl Locks {
    fn entry(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks.entry(id.to_owned()).or_default().clone()
    }

    pub async fn lock(&self, id: &str) -> Lock {
        self.entry(id).lock_owned().await
    }

    fn try_lock(&self, id: &str) -> Option<Lock> {
        self.entry(id).try_lock_owned().ok()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewUpload {
    file_name: String,
    content_type: String,
    size_bytes: u64,
    expires_in_days: Option<i64>,
    /// When the capture was made.
    captured_at: Option<i64>,
}

pub struct Part {
    id: i64,
    file: File,
    offset: u64,
    end: u64,
    _lock: Lock,
}

impl Part {
    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() as u64 > self.end - self.offset {
            return refuse(Code::TooLarge, "Chunk is too large");
        }
        self.file.write_all(bytes)?;
        self.offset += bytes.len() as u64;
        Ok(())
    }

    /// Returns the new offset. Without a sync for each chunk the pages of a fast upload count
    /// against the memory limit of the container until it is killed.
    pub fn finish(self, app: &App) -> Result<u64> {
        self.file.sync_data()?;
        let received = "UPDATE media SET received_at = ? WHERE id = ?";
        app.conn().execute(received, [app.now(), self.id])?;
        Ok(self.offset)
    }
}

pub fn prepare(data: &Path) -> Result<()> {
    let owner = |error: io::Error| {
        if error.kind() != io::ErrorKind::PermissionDenied {
            return error.into();
        }
        let user = rustix::process::geteuid().as_raw();
        let group = rustix::process::getegid().as_raw();
        Error::Internal(
            "The data folder is not writable",
            format!(
                "user {user}:{group} cannot write there. With Docker, for the folder of the host: \
             sudo chown -R {user}:{group} Data"
            ),
        )
    };
    fs::create_dir_all(data.join("media")).map_err(owner)?;
    // Links are secrets, and the files here have them as names. Not every file system has modes.
    let _ = fs::set_permissions(data, Permissions::from_mode(0o700));
    // Also with an existing "media": the database is made beside it.
    rustix::fs::access(data, rustix::fs::Access::WRITE_OK).map_err(|error| owner(error.into()))?;
    sync_dir(data)
}

impl App {
    fn media_dir(&self) -> PathBuf {
        self.config.data.join("media")
    }

    /// `draw`: a random id.
    pub fn create_upload(
        &self,
        account_id: i64,
        new: &NewUpload,
        mut draw: impl FnMut() -> String,
    ) -> Result<String> {
        let config = &self.config;
        let days = new.expires_in_days.unwrap_or(config.default_expiry_days);
        // The app can still have a time from before the maximum was lowered.
        let days = days.min(config.max_expiry_days);
        if new.size_bytes > config.max_file_bytes {
            return refuse(Code::TooLarge, "File is too large");
        }
        if new.file_name.trim().is_empty()
            || new.file_name.chars().count() > 255
            || !TYPES.contains(&new.content_type.as_str())
            || new.size_bytes == 0
            || days < 1
        {
            return refuse(Code::InvalidRequest, "Invalid upload");
        }
        if self.free_bytes()? < config.reserve_bytes.saturating_add(new.size_bytes) {
            return Err(NO_SPACE);
        }
        let now = self.now();
        let known = new.captured_at.filter(|at| (1..=now).contains(at));
        let captured_at = known.unwrap_or(now);
        loop {
            let id = draw();
            let db = self.conn();
            // Under the lock of the insert: two at once must not both fit.
            let space = Space::of(&db, account_id, config.space_limit, now)?;
            if !space.takes(new.size_bytes) {
                return Err(Error::Full(space));
            }
            let added = db.execute(
                "INSERT INTO media (public_id, account_id, file_name, content_type, size_bytes, created_at, received_at, expires_at, captured_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8)
                 ON CONFLICT DO NOTHING",
                params![
                    id, account_id, new.file_name, new.content_type, new.size_bytes as i64, now,
                    now + days * DAY, captured_at,
                ],
            )?;
            if added == 1 {
                return Ok(id);
            }
        }
    }

    pub fn put_poster(&self, _lock: Lock, account_id: i64, id: &str, poster: &[u8]) -> Result<()> {
        let media = self.own(account_id, id)?;
        if media.uploaded_at.is_some() {
            return refuse(Code::AlreadyPublished, "The upload is already published");
        }
        if media.content_type != "video/mp4" || !is_poster(poster) {
            return refuse(Code::InvalidRequest, "Not a poster of a video");
        }
        let needed = self
            .config
            .reserve_bytes
            .saturating_add(poster.len() as u64);
        if self.free_bytes()? < needed {
            return Err(NO_SPACE);
        }
        let path = self.poster_path(id);
        fs::create_dir_all(shard(&path))?;
        put_whole(&self.new_poster_path(id), &path, poster)
    }

    /// With its type.
    pub fn poster(&self, media: &Media) -> Option<(PathBuf, &'static str)> {
        if media.content_type != "video/mp4" {
            return None;
        }
        let path = self.poster_path(&media.public_id);
        let mut first = [0];
        File::open(&path).ok()?.read_exact(&mut first).ok()?;
        let jpeg = first == [0xff];
        Some((path, if jpeg { "image/jpeg" } else { "image/png" }))
    }

    /// The small picture, once it is made.
    pub fn thumb(&self, account_id: i64, id: &str) -> Result<Option<PathBuf>> {
        self.own_published(account_id, id)?;
        let path = self.thumb_path(id);
        Ok(path.exists().then_some(path))
    }

    /// None: there is nothing to draw it from.
    pub fn make_thumb(&self, _lock: Lock, account_id: i64, id: &str) -> Result<Option<PathBuf>> {
        let (media, file) = self.own_published(account_id, id)?;
        let path = self.thumb_path(id);
        if path.exists() {
            return Ok(Some(path));
        }
        let source = if media.content_type == "video/mp4" {
            self.poster(&media).map(|(poster, _)| poster)
        } else {
            Some(file)
        };
        let Some(small) = source.and_then(|source| thumbnail::draw(&source).ok()) else {
            return Ok(None);
        };
        if self.free_bytes()? < self.config.reserve_bytes {
            return Err(NO_SPACE);
        }
        put_whole(&self.new_thumb_path(id), &path, &small)?;
        Ok(Some(path))
    }

    pub fn upload_offset(&self, _lock: Lock, account_id: i64, id: &str) -> Result<u64> {
        let media = self.own(account_id, id)?;
        if media.uploaded_at.is_some() {
            return Ok(media.size_bytes);
        }
        file_size(&self.part_path(id))
    }

    pub fn open_part(&self, lock: Lock, account_id: i64, id: &str, offset: u64) -> Result<Part> {
        let media = self.own(account_id, id)?;
        let path = self.part_path(id);
        if media.uploaded_at.is_some() {
            return refuse(Code::AlreadyPublished, "All bytes are already uploaded");
        }
        if offset != file_size(&path)? {
            return refuse(Code::WrongOffset, "Wrong offset");
        }
        if self.free_bytes()? < self.config.reserve_bytes {
            return Err(NO_SPACE);
        }
        fs::create_dir_all(shard(&path))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.seek(SeekFrom::Start(offset))?;
        Ok(Part {
            id: media.id,
            file,
            offset,
            end: media.size_bytes.min(offset + CHUNK_BYTES),
            _lock: lock,
        })
    }

    /// Can be repeated once it is published; after a stop before that the upload starts again.
    pub fn complete_upload(
        &self,
        _lock: Lock,
        account_id: i64,
        id: &str,
        sha256: &str,
    ) -> Result<Media> {
        let mut media = self.own(account_id, id)?;
        if media.uploaded_at.is_some() {
            let known = media.sha256.as_deref().unwrap_or_default();
            if !known.eq_ignore_ascii_case(sha256) {
                return refuse(Code::HashMismatch, "SHA-256 mismatch");
            }
            self.whole_file(&media)?;
            return Ok(media);
        }
        let path = self.path(id);
        let part = self.part_path(id);
        if file_size(&part)? != media.size_bytes {
            return refuse(Code::Incomplete, "Upload is not complete");
        }
        let file = File::open(&part)?;
        let sha256 = verify(&file, &media.content_type, sha256)?;
        file.sync_all()?;
        fs::rename(&part, &path)?;
        // The shard itself may be new, so its entry in the parent needs the sync too.
        sync_dir(shard(&path))?;
        sync_dir(&self.media_dir())?;

        let now = self.now();
        let published = self.conn().execute(
            "UPDATE media SET uploaded_at = ?1, sha256 = ?3 WHERE public_id = ?2 AND expires_at > ?1",
            (now, id, &sha256),
        )?;
        if published == 0 {
            return Err(NOT_FOUND);
        }
        self.changes.add(account_id);
        media.uploaded_at = Some(now);
        media.sha256 = Some(sha256);
        Ok(media)
    }

    /// Any state, expired included; false when the account has no such item.
    pub fn delete_media(&self, _lock: Lock, account_id: i64, id: &str) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM media WHERE public_id = ? AND account_id = ?)";
        let own = self
            .conn()
            .query_row(sql, (id, account_id), |row| row.get(0))?;
        if own {
            self.remove(id)?;
        }
        Ok(own)
    }

    /// Deletes what is expired or abandoned. A busy item waits for the next sweep, a failing one
    /// does not stop the rest.
    pub fn sweep_media(&self) -> Result<()> {
        let now = self.now();
        let due = "expires_at <= ?1 OR uploaded_at IS NULL AND received_at <= ?2";
        let abandoned = now - ABANDONED_AFTER;
        let ids = self
            .conn()
            .prepare(&format!("SELECT public_id FROM media WHERE {due}"))?
            .query_map((now, abandoned), |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let mut result = Ok(());
        for id in ids {
            let Some(_lock) = self.locks.try_lock(&id) else {
                continue;
            };
            let sweep = || {
                // Again under the lock: the upload may just have been completed.
                let still_due = self.conn().query_row(
                    &format!(
                        "SELECT EXISTS (SELECT 1 FROM media WHERE public_id = ?3 AND ({due}))"
                    ),
                    (now, abandoned, &id),
                    |row| row.get(0),
                )?;
                if still_due { self.remove(&id) } else { Ok(()) }
            };
            result = sweep().and(result);
        }
        result
    }

    /// The row and the file of a published, unexpired item whose file is whole.
    pub fn published(&self, id: &str) -> Result<(Media, PathBuf)> {
        let media = find(&self.conn(), id, self.now())?
            .filter(|media| media.uploaded_at.is_some())
            .ok_or(NOT_FOUND)?;
        let file = self.whole_file(&media)?;
        Ok((media, file))
    }

    fn free_bytes(&self) -> Result<u64> {
        Ok(self.disk()?.1)
    }

    /// Used bytes of the file system and those free for us: it can keep a part for root.
    pub fn disk(&self) -> Result<(u64, u64)> {
        let disk = rustix::fs::statvfs(&self.config.data).map_err(io::Error::from)?;
        let used = disk.f_blocks.saturating_sub(disk.f_bfree);
        Ok((used * disk.f_frsize, disk.f_bavail * disk.f_frsize))
    }

    fn own(&self, account_id: i64, id: &str) -> Result<Media> {
        find(&self.conn(), id, self.now())?
            .filter(|media| media.account_id == account_id)
            .ok_or(NOT_FOUND)
    }

    pub fn own_published(&self, account_id: i64, id: &str) -> Result<(Media, PathBuf)> {
        let media = self.own(account_id, id)?;
        if media.uploaded_at.is_none() {
            return Err(NOT_FOUND);
        }
        let file = self.whole_file(&media)?;
        Ok((media, file))
    }

    pub fn whole_file(&self, media: &Media) -> Result<PathBuf> {
        let path = self.path(&media.public_id);
        fs::metadata(&path)
            .is_ok_and(|file| file.is_file() && file.len() == media.size_bytes)
            .then_some(path)
            .ok_or_else(|| {
                Error::Internal(
                    "The file of a published item is missing or cut",
                    "the file of a published item is missing or cut".into(),
                )
            })
    }

    pub fn listable(&self, media: &Media) -> bool {
        self.whole_file(media)
            .inspect_err(|error| {
                if let Error::Internal(reason, details) = error {
                    telemetry::error(reason, details);
                }
            })
            .is_ok()
    }

    fn remove(&self, id: &str) -> Result<()> {
        // First: after a stop on the way a row without its file would be listed until its link ends.
        let gone = "UPDATE media SET expires_at = 0 WHERE public_id = ? RETURNING account_id";
        let account = self.conn().query_row(gone, [id], |row| row.get(0))?;
        self.changes.add(account);
        let path = self.path(id);
        for path in [
            &path,
            &self.part_path(id),
            &self.poster_path(id),
            &self.new_poster_path(id),
            &self.thumb_path(id),
            &self.new_thumb_path(id),
        ] {
            match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }
        if shard(&path).exists() {
            sync_dir(shard(&path))?;
        }
        self.conn()
            .execute("DELETE FROM media WHERE public_id = ?", [id])?;
        Ok(())
    }

    fn path(&self, id: &str) -> PathBuf {
        self.media_dir().join(&id[..2]).join(id)
    }

    fn part_path(&self, id: &str) -> PathBuf {
        self.path(id).with_extension("part")
    }

    fn poster_path(&self, id: &str) -> PathBuf {
        self.path(id).with_extension("poster")
    }

    fn new_poster_path(&self, id: &str) -> PathBuf {
        self.path(id).with_extension("poster.part")
    }

    fn thumb_path(&self, id: &str) -> PathBuf {
        self.path(id).with_extension("thumb")
    }

    fn new_thumb_path(&self, id: &str) -> PathBuf {
        self.path(id).with_extension("thumb.part")
    }
}

fn find(db: &Connection, id: &str, now: i64) -> Result<Option<Media>> {
    Ok(db
        .query_row(
            "SELECT * FROM media WHERE public_id = ? AND expires_at > ?",
            (id, now),
            Media::from_row,
        )
        .optional()?)
}

/// Returns the hash in lowercase.
fn verify(file: &File, content_type: &str, sha256: &str) -> Result<String> {
    let mut head = [0; 8];
    let read = file.read_at(&mut head, 0)?;
    let mut hash = Sha256::new();
    let mut reader = file;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match reader.read(&mut buffer)? {
            0 => break,
            count => hash.update(&buffer[..count]),
        }
    }
    let hash = hex(&hash.finalize());
    if !hash.eq_ignore_ascii_case(sha256) {
        return refuse(Code::HashMismatch, "SHA-256 mismatch");
    }
    let detected = match &head[..read] {
        b"\x89PNG\r\n\x1a\n" => "image/png",
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "image/gif",
        [_, _, _, _, b'f', b't', b'y', b'p'] => "video/mp4",
        _ => "",
    };
    if detected != content_type {
        return refuse(Code::WrongType, "File is not of the declared type");
    }
    Ok(hash)
}

/// A whole PNG or JPEG of a size chats take. Its parts are walked, nothing is decoded.
fn is_poster(file: &[u8]) -> bool {
    is_png(file) || is_jpeg(file)
}

fn fits(width: u32, height: u32) -> bool {
    (1..=1280).contains(&width) && (1..=720).contains(&height)
}

fn is_png(file: &[u8]) -> bool {
    let Some(mut rest) = file.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    let number = |bytes: &[u8]| {
        let bytes = bytes.first_chunk().copied();
        bytes.map_or(0, u32::from_be_bytes)
    };
    let (mut first, mut pixels) = (true, false);
    while let Some((head, body)) = rest.split_at_checked(8) {
        // The data and its CRC.
        let length = number(head) as usize;
        let Some((data, next)) = body.split_at_checked(length.saturating_add(4)) else {
            return false;
        };
        let kind = &head[4..];
        let header = kind == b"IHDR" && length == 13;
        if first && !(header && fits(number(data), number(&data[4..]))) {
            return false;
        }
        first = false;
        pixels |= kind == b"IDAT";
        if kind == b"IEND" {
            return pixels && next.is_empty();
        }
        rest = next;
    }
    false
}

fn is_jpeg(file: &[u8]) -> bool {
    let Some(mut rest) = file.strip_prefix(b"\xff\xd8") else {
        return false;
    };
    let number = |high: u8, low: u8| u16::from_be_bytes([high, low]);
    let (mut framed, mut pixels) = (false, false);
    while let [0xff, kind, next @ ..] = rest {
        if *kind == 0xd9 {
            return pixels && next.is_empty();
        }
        let [high, low, ..] = next else {
            return false;
        };
        let Some((segment, next)) = next.split_at_checked(number(*high, *low).into()) else {
            return false;
        };
        rest = next;
        match (kind, segment) {
            // Baseline, extended and progressive frames.
            (0xc0..=0xc2, [_, _, _, h1, h2, w1, w2, ..]) if !framed => {
                framed = fits(number(*w1, *w2).into(), number(*h1, *h2).into());
                if !framed {
                    return false;
                }
            }
            (0xda, [_, _, _, ..]) if framed => {
                pixels = true;
                // In the pixels 0xff is followed by zero or by a restart mark.
                let mark = |pair: &[u8]| pair[0] == 0xff && !matches!(pair[1], 0 | 0xd0..=0xd7);
                let Some(end) = rest.windows(2).position(mark) else {
                    return false;
                };
                rest = &rest[end..];
            }
            (0xc4 | 0xdb | 0xdd | 0xe0..=0xef | 0xfe, [_, _, ..]) => {}
            _ => return false,
        }
    }
    false
}

fn put_whole(new: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(fs::rename(new, path)?)
}

fn file_size(path: &Path) -> Result<u64> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

fn shard(path: &Path) -> &Path {
    path.parent().expect("a media path has a parent")
}

pub fn sync_dir(path: &Path) -> Result<()> {
    Ok(File::open(path)?.sync_all()?)
}
