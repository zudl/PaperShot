use std::cell::RefCell;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ureq::http::{Method, Request, Response};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, Body};

use super::ways::Ways;
use super::{Credentials, Failure, Live, Request as Upload};
use crate::brand::VERSION;
use crate::cloud::Page;
use crate::cloud::Space;

/// Everything but the question who the server is.
pub(super) const API: &str = "/api/1";
const CHUNK_LIMIT: usize = 16 * 1024 * 1024;
/// The link waits for it.
const POSTER_TIMEOUT: Duration = Duration::from_secs(5);
const RESPONSE_LIMIT: u64 = 64 * 1024;
/// 200 rows of the library, or a small picture.
const PAGE_LIMIT: u64 = 1024 * 1024;
pub(super) const WAIT: Duration = Duration::from_secs(60);
const CONNECT: Duration = Duration::from_secs(5);
pub(super) const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });
/// For a small request where there is another address to go to.
pub(super) const SOON: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

pub(crate) struct Client {
    pub account: String,
    pub origin: String,
    pub server: String,
    ways: Arc<Ways>,
    /// Of this upload: the address in use last, those before it did not work.
    tried: RefCell<Vec<String>>,
    token: String,
    pub live: Live,
    agent: Agent,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Create<'a> {
    file_name: &'a str,
    content_type: &'static str,
    size_bytes: u64,
    captured_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_in_days: Option<u16>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Remote {
    pub public_id: String,
    pub chunk_bytes: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Published {
    pub url: String,
    pub expires_at: u64,
}

#[derive(Deserialize)]
struct Offset {
    offset: u64,
}

/// Of every error of the server; a proxy or a provider on the way has another one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Refusal {
    status: u16,
    #[serde(rename = "errorMessage")]
    _message: String,
    error_code: Code,
    space: Option<Space>,
}

/// Those that mean something here; there are more, and new ones can come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Unauthorized,
    NotFound,
    /// The server no longer has the protocol of this client.
    UnsupportedVersion,
    TimedOut,
    TooLarge,
    DiskFull,
    SpaceLimit,
    Internal,
    #[serde(other)]
    Other,
}

#[derive(Serialize)]
struct Complete<'a> {
    sha256: &'a str,
}

impl Client {
    pub fn new(credentials: Credentials) -> Self {
        Self {
            account: credentials.account,
            tried: RefCell::new(vec![credentials.origin.clone()]),
            ways: credentials.ways,
            origin: credentials.origin,
            server: credentials.server,
            token: credentials.token,
            live: credentials.live,
            agent: agent(WAIT),
        }
    }

    pub fn is_of(&self, credentials: &Credentials) -> bool {
        self.origin == credentials.origin && self.token == credentials.token
    }

    /// For another thread.
    pub fn again(&self) -> Self {
        Self::new(Credentials {
            account: self.account.clone(),
            origin: self.origin.clone(),
            server: self.server.clone(),
            ways: self.ways.clone(),
            token: self.token.clone(),
            live: self.live.clone(),
        })
    }

    /// Before each upload.
    pub fn begin(&self) -> Result<(), Failure> {
        self.tried.replace(vec![self.ways.ready(&self.server)?]);
        Ok(())
    }

    pub fn has_reserve(&self) -> bool {
        self.ways.has_reserve()
    }

    fn small(&self) -> Duration {
        if self.has_reserve() { SOON } else { WAIT }
    }

    /// To another address of the server, each one once in an upload.
    pub fn go_over(&self) -> bool {
        let found = self.ways.find(&self.server, &self.tried.borrow());
        let is_found = found.is_some();
        self.tried.borrow_mut().extend(found);
        is_found
    }

    /// A small request, at each address of the server that answers until one does it.
    pub fn over<T>(&self, act: impl Fn(&Self) -> Result<T, Failure>) -> Result<T, Failure> {
        if !self.live.load(Ordering::Relaxed) {
            return Err(Failure::SessionChanged);
        }
        self.begin()?;
        loop {
            match act(self) {
                Err(Failure::Network | Failure::Foreign(_)) if self.go_over() => {}
                Err(Failure::Refused(Code::Unauthorized)) => return Err(Failure::SignInRequired),
                done => return done,
            }
        }
    }

    /// Of the own files, newest first; `before`: of the page before.
    pub fn page(&self, before: Option<&str>) -> Result<Page, Failure> {
        let path = match before {
            Some(before) => {
                let before = utf8_percent_encode(before, NON_ALPHANUMERIC);
                format!("/media?before={before}")
            }
            None => "/media".into(),
        };
        json_within(PAGE_LIMIT, self.request(Method::GET, &path, "", &[])?)
    }

    pub fn thumb(&self, public_id: &str) -> Result<Vec<u8>, Failure> {
        let path = format!("/media/{public_id}/thumb");
        let answer = self.request(Method::GET, &path, "", &[])?;
        // A page in the place of the server is no picture.
        let picture = answer.headers().get("Content-Type");
        if picture.is_none_or(|kind| kind != "image/jpeg") {
            return Err(Failure::Foreign(200));
        }
        body(PAGE_LIMIT, answer)
    }

    /// The bytes after the first `from`.
    pub fn file(&self, public_id: &str, from: u64) -> Result<impl Read + use<>, Failure> {
        let path = format!("/media/{public_id}/content");
        let answer = self.ask(WAIT, Method::GET, &path, "", &[], from)?;
        Ok(answer.into_body().into_reader())
    }

    pub fn refresh(&self, launched: bool) {
        if self.ways.is_due() || launched && self.ways.known().via.is_some() {
            let client = self.again();
            thread::spawn(move || client.ways.refresh(&client.server, &client.token));
        }
    }

    pub fn create(&self, upload: &Upload, size_bytes: u64) -> Result<Remote, Failure> {
        let output = &upload.target.output;
        let file_name = output
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "Invalid output file name")
            })?;
        let request = Create {
            file_name,
            content_type: content_type(output)?,
            size_bytes,
            captured_at: upload.captured_at,
            expires_in_days: upload.expires_in_days,
        };
        let body = serde_json::to_vec(&request).map_err(io::Error::from)?;
        let wait = self.small();
        let answer = self
            .request_within(wait, Method::POST, "/media", "application/json", &body)
            .map_err(|failure| match failure {
                Failure::Full { used, limit, .. } => Failure::Full {
                    used,
                    limit,
                    needed: size_bytes,
                },
                failure => failure,
            })?;
        let remote: Remote = json(answer)?;
        if !valid_public_id(&remote.public_id) || !(1..=CHUNK_LIMIT).contains(&remote.chunk_bytes) {
            return Err(Failure::InvalidResponse);
        }
        Ok(remote)
    }

    pub fn offset(&self, remote: &Remote) -> Result<u64, Failure> {
        let next: Offset =
            json(self.request_within(self.small(), Method::GET, &remote_path(remote), "", &[])?)?;
        Ok(next.offset)
    }

    pub fn chunk(
        &self,
        remote: &Remote,
        offset: u64,
        bytes: &[u8],
        wait: Duration,
    ) -> Result<u64, Failure> {
        let path = format!("{}/content?offset={offset}", remote_path(remote));
        let kind = "application/octet-stream";
        let next: Offset = json(self.request_within(wait, Method::PUT, &path, kind, bytes)?)?;
        Ok(next.offset)
    }

    pub fn complete(&self, remote: &Remote, sha256: &str) -> Result<Published, Failure> {
        let path = format!("{}/complete", remote_path(remote));
        let body = serde_json::to_vec(&Complete { sha256 }).map_err(io::Error::from)?;
        let published: Published =
            json(self.request(Method::POST, &path, "application/json", &body)?)?;
        let is_link = is_web(&published.url);
        is_link.then_some(published).ok_or(Failure::InvalidResponse)
    }

    /// The picture chats show for a video.
    pub fn poster(&self, remote: &Remote, jpeg: &[u8]) -> Result<(), Failure> {
        let path = format!("{}/poster", remote_path(remote));
        self.request_within(POSTER_TIMEOUT, Method::PUT, &path, "image/jpeg", jpeg)?;
        Ok(())
    }

    pub fn delete(&self, public_id: &str) -> Result<(), Failure> {
        match self.request(Method::DELETE, &format!("/media/{public_id}"), "", &[]) {
            // Nothing in it, unlike in a page in the place of the server.
            Ok(mut answer) => match answer.body_mut().read_to_vec() {
                Ok(body) if body.is_empty() => Ok(()),
                _ => Err(Failure::Foreign(200)),
            },
            Err(Failure::Refused(Code::NotFound)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Ends the token on the server.
    pub fn disconnect(&self) -> Result<(), Failure> {
        self.request_within(SOON, Method::DELETE, "/device", "", &[])?;
        Ok(())
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        content_type: &str,
        body: &[u8],
    ) -> Result<Response<Body>, Failure> {
        self.request_within(WAIT, method, path, content_type, body)
    }

    fn request_within(
        &self,
        wait: Duration,
        method: Method,
        path: &str,
        content_type: &str,
        body: &[u8],
    ) -> Result<Response<Body>, Failure> {
        self.ask(wait, method, path, content_type, body, 0)
    }

    fn ask(
        &self,
        wait: Duration,
        method: Method,
        path: &str,
        content_type: &str,
        body: &[u8],
        from: u64,
    ) -> Result<Response<Body>, Failure> {
        let tried = self.tried.borrow();
        let address = tried.last().unwrap_or(&self.origin);
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("{address}{API}{path}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .header(APP, app());
        if !content_type.is_empty() {
            builder = builder.header("Content-Type", content_type);
        }
        if from > 0 {
            builder = builder.header("Range", format!("bytes={from}-"));
        }
        let request = builder.body(body).map_err(|_| Failure::InvalidResponse)?;
        // Where there is another address nobody waits long for this one.
        let connect = self.has_reserve().then_some(CONNECT);
        let request = self.agent.configure_request(request);
        let request = request.timeout_global(Some(wait)).timeout_resolve(connect);
        let request = request.timeout_connect(connect).build();
        let response = self.agent.run(request).map_err(|_| Failure::Network)?;
        let status = response.status().as_u16();
        let is_done = if from > 0 {
            status == 206
        } else {
            response.status().is_success()
        };
        if is_done {
            return Ok(response);
        }
        Err(refused(response))
    }
}

pub(super) fn refused(response: Response<Body>) -> Failure {
    let status = response.status().as_u16();
    let refusal = json::<Refusal>(response).ok();
    match refusal.filter(|refusal| refusal.status == status) {
        Some(Refusal {
            error_code: Code::SpaceLimit,
            space:
                Some(Space {
                    used,
                    limit: Some(limit),
                }),
            ..
        }) => Failure::Full {
            used,
            limit,
            needed: 0,
        },
        Some(refusal) => Failure::Refused(refusal.error_code),
        None => Failure::Foreign(status),
    }
}

/// Goes with every token: the administrators of the server see who needs an update.
pub(super) const APP: &str = "PaperShot-App";

pub(super) fn app() -> String {
    format!("{} {VERSION}", std::env::consts::OS)
}

pub(crate) fn agent(timeout: Duration) -> Agent {
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

pub(super) fn json<T: DeserializeOwned>(response: Response<Body>) -> Result<T, Failure> {
    json_within(RESPONSE_LIMIT, response)
}

fn json_within<T: DeserializeOwned>(limit: u64, response: Response<Body>) -> Result<T, Failure> {
    serde_json::from_slice(&body(limit, response)?).map_err(|_| Failure::Foreign(200))
}

fn body(limit: u64, mut response: Response<Body>) -> Result<Vec<u8>, Failure> {
    let body = response.body_mut().with_config().limit(limit);
    body.read_to_vec().map_err(|_| Failure::Network)
}

fn remote_path(remote: &Remote) -> String {
    format!("/media/{}", remote.public_id)
}

/// The system opens other addresses with other programs.
pub(crate) fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

pub(crate) fn valid_public_id(id: &str) -> bool {
    (8..=22).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn content_type(path: &Path) -> io::Result<&'static str> {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("png") => Ok("image/png"),
        Some("gif") => Ok("image/gif"),
        Some("mp4") => Ok("video/mp4"),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unsupported output extension",
        )),
    }
}
