//! The folder of the application, filled by its maintainer: downloads for people and the feed of the updates.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::extract::{self, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use serde::Deserialize;
use tower_http::services::ServeFile;

use crate::app::App;
use crate::error::Result;
use crate::public::missing;
use crate::telemetry;

pub fn router() -> Router<App> {
    Router::new().route("/updates/{file}", get(file))
}

fn manifest(name: &str) -> bool {
    name.ends_with(".json") || name.ends_with(".json.minisig")
}

fn served(name: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
    name.bytes().all(plain)
        && !name.starts_with('.')
        && (manifest(name)
            || [".zip", ".exe", ".deb"]
                .iter()
                .any(|end| name.ends_with(end)))
}

async fn file(
    State(app): State<App>,
    extract::Path(name): extract::Path<String>,
    request: Request,
) -> Result<Response> {
    let folder = app.config.client.as_ref().filter(|_| served(&name));
    let path = folder.map(|folder| folder.join(&name));
    if let Some(path) = app.run(|_| Ok(path.filter(|path| path.is_file()))).await? {
        let mut response = ServeFile::new(path).try_call(request).await?.map(Body::new);
        if response.status() != StatusCode::NOT_FOUND {
            // The names of the others carry the version.
            let cache = if manifest(&name) {
                "no-store"
            } else {
                "public, max-age=3600"
            };
            let cache = HeaderValue::from_static(cache);
            response.headers_mut().insert(header::CACHE_CONTROL, cache);
            if name.ends_with(".deb") {
                let kind = HeaderValue::from_static("application/vnd.debian.binary-package");
                response.headers_mut().insert(header::CONTENT_TYPE, kind);
            }
            return Ok(response);
        }
    }
    Ok(missing(State(app)).await)
}

#[derive(Clone, Copy, PartialEq)]
pub enum System {
    MacOs,
    Windows,
    Linux,
}

/// System, processor, package suffix and update feed.
pub const DOWNLOADS: [(System, &str, &str, &str); 4] = [
    (
        System::MacOs,
        "Apple silicon and Intel",
        "-macos-universal.zip",
        "macos",
    ),
    (System::Windows, "x64", "-windows-x64-setup.zip", "windows"),
    (System::Linux, "x64 (amd64)", "-linux-amd64.deb", "linux"),
    (System::Linux, "ARM64", "-linux-arm64.deb", "linux-arm64"),
];

impl System {
    pub const ALL: [Self; 3] = [Self::MacOs, Self::Windows, Self::Linux];

    pub fn title(self) -> &'static str {
        match self {
            Self::MacOs => "macOS",
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }

    pub fn needs(self) -> &'static str {
        match self {
            Self::MacOs => "macOS 15 or later",
            Self::Windows => "Windows 10 (2004) or later",
            Self::Linux => "Ubuntu or Kubuntu 26.04 or later",
        }
    }

    /// In the names of the feed and in what the apps say of themselves.
    pub fn name(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }
}

pub struct Download {
    pub system: System,
    pub processor: &'static str,
    pub file: String,
    pub version: [u32; 3],
    pub bytes: u64,
}

impl Download {
    pub fn kind(&self) -> &str {
        self.file.rsplit_once('.').map_or("", |(_, kind)| kind)
    }
}

/// By processor; None: the file is not in the folder.
pub fn files(downloads: &[Download], system: System) -> Vec<(&'static str, Option<&Download>)> {
    let all = DOWNLOADS.iter().filter(|(own, ..)| *own == system);
    all.map(|(_, processor, _, _)| {
        let own = |found: &&Download| found.system == system && found.processor == *processor;
        (*processor, downloads.iter().find(own))
    })
    .collect()
}

/// What the installed apps of a system find.
pub struct Update {
    /// None: the manifest cannot be read.
    pub version: Option<[u32; 3]>,
    /// With its signature and the file it names. Only the apps check what is in them.
    pub whole: bool,
}

/// None: this processor has no feed.
pub fn update(folder: &Path, feed: &str) -> Option<Update> {
    #[derive(Deserialize)]
    struct Manifest {
        version: String,
        file: String,
    }
    let name = format!("update-{feed}.json");
    let there = |name: &str| served(name) && folder.join(name).is_file();
    let signed = there(&format!("{name}.minisig"));
    let text = fs::read(folder.join(&name));
    if matches!(&text, Err(error) if error.kind() == ErrorKind::NotFound) && !signed {
        return None;
    }
    let manifest = text
        .ok()
        .and_then(|text| serde_json::from_slice::<Manifest>(&text).ok());
    Some(Update {
        whole: signed
            && manifest
                .as_ref()
                .is_some_and(|manifest| there(&manifest.file)),
        version: manifest.and_then(|manifest| number(&manifest.version)),
    })
}

pub fn downloads(folder: &Path) -> Vec<Download> {
    let names: Vec<String> = match fs::read_dir(folder) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| served(name))
            .collect(),
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                let folder = folder.display();
                telemetry::error(
                    "The folder of the app cannot be read",
                    format!("PAPERSHOT_CLIENT {folder}: {error}"),
                );
            }
            return vec![];
        }
    };
    let newest = |(system, processor, end, _): (System, &'static str, &str, &str)| {
        let found = names.iter().filter_map(|name| {
            let title = name.strip_suffix(end)?;
            let version = version(title)?;
            // One that knows this server; it gets the newer version by itself.
            let preset = title.contains("-preset-");
            let file = fs::metadata(folder.join(name)).ok()?;
            file.is_file()
                .then_some((preset, version, name, file.len()))
        });
        found.max().map(|(_, version, file, bytes)| Download {
            system,
            processor,
            version,
            file: file.clone(),
            bytes,
        })
    };
    DOWNLOADS.into_iter().filter_map(newest).collect()
}

fn version(title: &str) -> Option<[u32; 3]> {
    number(title.rsplit_once('-')?.1)
}

pub fn number(version: &str) -> Option<[u32; 3]> {
    let numbers: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
    numbers?.try_into().ok()
}
