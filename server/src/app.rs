use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use rusqlite::Connection;

use crate::changes::Changes;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::key::Key;
use crate::{auth, devices, store};

pub const DAY: i64 = 24 * 60 * 60 * 1000;

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/1.sql"),
    include_str!("../migrations/2.sql"),
    include_str!("../migrations/3.sql"),
];

fn open_database(path: &Path) -> Result<Connection> {
    let mut db = Connection::open(path)?;
    // FULL: an acknowledged complete or delete must survive a power cut; WAL with NORMAL may lose it.
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA busy_timeout = 5000;",
    )?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let version = version as usize;
    if version > MIGRATIONS.len() {
        return Err(Error::Internal(
            "The database is newer",
            "the database was written by a newer server: update the server".into(),
        ));
    }
    for (index, migration) in MIGRATIONS.iter().enumerate().skip(version) {
        let step = db.transaction()?;
        step.execute_batch(migration)?;
        step.pragma_update(None, "user_version", index as i64 + 1)?;
        step.commit()?;
    }
    Ok(db)
}

#[derive(Clone)]
pub struct App(Arc<Inner>);

pub struct Inner {
    pub config: Config,
    pub key: Key,
    pub locks: store::Locks,
    /// One small picture is made at a time.
    pub thumbs: Arc<tokio::sync::Mutex<()>>,
    pub codes: devices::Codes,
    pub refusals: auth::Refusals,
    pub changes: Changes,
    db: Mutex<Connection>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Deref for App {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl App {
    pub fn open(config: Config, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Result<Self> {
        let (key, db) = store::prepare(&config.data)
            .and_then(|()| Key::open(&config.data))
            .and_then(|key| Ok((key, open_database(&config.data.join("papershot.db"))?)))
            .map_err(|error| {
                Error::Internal(
                    "The data folder cannot be opened",
                    format!("PAPERSHOT_DATA {}: {error}", config.data.display()),
                )
            })?;
        Ok(Self(Arc::new(Inner {
            config,
            key,
            locks: store::Locks::default(),
            thumbs: Arc::default(),
            codes: devices::Codes::default(),
            refusals: auth::Refusals::default(),
            changes: Changes::new(clock()),
            db: Mutex::new(db),
            clock: Box::new(clock),
        })))
    }

    /// Epoch milliseconds.
    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// Blocks; never hold it during file IO.
    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn db<T: Send + 'static>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |app| action(&app.conn())).await
    }

    /// Runs `action` on a thread that may block. It runs to its end even when the caller goes away.
    pub async fn run<T: Send + 'static>(
        &self,
        action: impl FnOnce(&App) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let app = self.clone();
        tokio::task::spawn_blocking(move || action(&app))
            .await
            .map_err(|error| Error::Internal("A task panicked", format!("task: {error}")))?
    }
}

pub fn system_clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64)
}

pub fn secret<const BYTES: usize>() -> String {
    let mut bytes = [0; BYTES];
    getrandom::fill(&mut bytes).expect("random numbers of the system");
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

/// The id in a link: a double click takes all of it, and chats do not cut it.
pub fn link_id() -> String {
    const LETTERS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut id = String::with_capacity(8);
    while id.len() < 8 {
        let mut byte = [0];
        getrandom::fill(&mut byte).expect("random numbers of the system");
        // 248 = 4 * 62: the bytes above would make some letters more likely.
        if byte[0] < 248 {
            id.push(LETTERS[usize::from(byte[0]) % LETTERS.len()].into());
        }
    }
    id
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn utc_date(ms: i64) -> String {
    let time = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    time.date_naive().to_string()
}
