//! The files of the person on the server: their list, kept for when it is away, and their bytes.

pub(crate) mod sync;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::history::{now, write_atomic};
use crate::upload::service::{Client, valid_public_id};
use crate::upload::{Failure, Upload};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub public_id: String,
    pub url: String,
    pub file_name: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub created_at: u64,
    /// A server that does not know it says nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    pub expires_at: u64,
}

impl Row {
    pub fn captured(&self) -> u64 {
        self.captured_at.unwrap_or(self.created_at)
    }

    pub fn updated(&self) -> u64 {
        self.updated_at.unwrap_or(self.created_at)
    }

    /// `None`: nothing the history can hold.
    pub fn extension(&self) -> Option<&'static str> {
        match self.content_type.as_str() {
            "image/png" => Some("png"),
            "image/gif" => Some("gif"),
            "video/mp4" => Some("mp4"),
            _ => None,
        }
    }

    /// A name for the file here: the one it has came over the network.
    pub fn local_name(&self) -> Option<String> {
        let extension = self.extension()?;
        let stem = Path::new(&self.file_name).file_stem();
        let stem = stem.unwrap_or_default().to_string_lossy();
        let stem = stem.replace(
            |letter: char| letter.is_control() || r#"<>:"/\|?*"#.contains(letter),
            "-",
        );
        let stem = stem.trim_matches([' ', '.']);
        // The history has a file of this name.
        let taken = stem.is_empty() || stem.eq_ignore_ascii_case("original");
        let stem = if taken { "Capture" } else { stem };
        let stem: String = stem.chars().take(80).collect();
        Some(format!("{stem}.{extension}"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    server_now: u64,
    items: Vec<Row>,
    /// Says nothing by itself.
    next: Option<String>,
    /// On the first page.
    space: Option<Space>,
}

/// Bytes on the server; `limit`: that the person may have there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Space {
    #[serde(rename = "usedBytes")]
    pub used: u64,
    #[serde(rename = "limitBytes")]
    pub limit: Option<u64>,
}

/// All live files of one account, as the server had them at `read_at`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct List {
    #[serde(rename = "accountId")]
    pub account: String,
    #[serde(rename = "serverKey")]
    pub server: String,
    /// Epoch ms, of this computer; 0: never.
    pub read_at: u64,
    /// The time of the server then; 0: not known.
    pub server_now: u64,
    pub space: Space,
    pub rows: Vec<Row>,
}

const FILE: &str = "list.json";

impl List {
    pub fn load(folder: &Path) -> Self {
        let bytes = fs::read(folder.join(FILE)).unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        write_atomic(&folder.join(FILE), &serde_json::to_vec(self)?)
    }

    /// All of it or nothing: a part would look like deleted files.
    pub(crate) fn read(client: &Client) -> Result<Self, Failure> {
        let read_at = now();
        let first = client.over(|client| client.page(None))?;
        let space = first.space.ok_or(Failure::InvalidResponse)?;
        let (mut rows, mut next) = (first.items, first.next);
        let mut seen = HashSet::new();
        while let Some(before) = next {
            let page = client.over(|client| client.page(Some(&before)))?;
            rows.extend(page.items);
            next = page.next;
            if !seen.insert(before) {
                return Err(Failure::InvalidResponse);
            }
        }
        rows.retain(valid);
        Ok(Self {
            account: client.account.clone(),
            server: client.server.clone(),
            read_at,
            server_now: first.server_now,
            space,
            rows,
        })
    }

    /// What the clock of the server says at `now`: links end by that one, and the one here can be wrong.
    pub fn time(&self, now: u64) -> u64 {
        match self.server_now {
            0 => now,
            then => then.saturating_add(now.saturating_sub(self.read_at)),
        }
    }

    pub fn owns(&self, link: &Upload) -> bool {
        self.account == link.account && self.server == link.server
    }

    pub fn by_id(&self) -> HashMap<&str, &Row> {
        let rows = self.rows.iter();
        rows.map(|row| (row.public_id.as_str(), row)).collect()
    }

    pub fn link(&self, row: &Row, output_rev: u64) -> Upload {
        Upload {
            account: self.account.clone(),
            server: self.server.clone(),
            public_id: row.public_id.clone(),
            url: row.url.clone(),
            output_rev,
            expires_at: row.expires_at,
        }
    }
}

/// The id becomes a file name, the url goes to the browser.
fn valid(row: &Row) -> bool {
    let web = ["https://", "http://"];
    valid_public_id(&row.public_id) && web.iter().any(|web| row.url.starts_with(web))
}

/// Writes the file of `row` to `to`, checked. A dropped connection goes on where it was.
pub(crate) fn fetch(
    client: &Client,
    row: &Row,
    to: &Path,
    stop: &AtomicBool,
    mut moved: impl FnMut(f64),
) -> Result<(), Failure> {
    const RECONNECTS: u8 = 3;
    let mut file = File::create(to)?;
    let mut hash = Sha256::new();
    let (mut done, mut reconnects) = (0, 0);
    let mut bytes = vec![0; 256 * 1024];
    while done < row.size_bytes {
        let before = done;
        // The addresses are tried only for the answer: its bytes can take long.
        let mut answer = client.over(|client| client.file(&row.public_id, done))?;
        while let Ok(count @ 1..) = answer.read(&mut bytes) {
            if stop.load(Ordering::Relaxed) {
                return Err(Failure::Cancelled);
            }
            done += count as u64;
            if done > row.size_bytes {
                return Err(Failure::InvalidResponse);
            }
            hash.update(&bytes[..count]);
            file.write_all(&bytes[..count])?;
            moved(done as f64 / row.size_bytes as f64);
        }
        reconnects = if done > before { 0 } else { reconnects + 1 };
        if reconnects == RECONNECTS {
            return Err(Failure::Network);
        }
    }
    file.sync_all()?;
    let hash = format!("{:x}", hash.finalize());
    if row.sha256 != hash {
        return Err(Failure::InvalidResponse);
    }
    Ok(())
}
