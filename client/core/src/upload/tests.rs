use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::prelude::{BASE64_STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};

use super::ways::{Known, Ways};
use super::*;
use crate::cloud::{List, Row, fetch};

const API: &str = "/api/1/media";
const OWNER: &str = "owner@example.test";
const ID: &str = "Ab3dEf9h";
const WAIT: Duration = Duration::from_secs(9);

enum Fault {
    ShortChunk,
    Status(u16),
    Foreign(u16),
    Paused(Sender<()>, Receiver<()>),
}

#[derive(Default)]
struct Server {
    size: usize,
    bytes: Vec<u8>,
    complete: bool,
    lose_complete_reply: bool,
    refuse_delete: bool,
    full: bool,
    lose_replies_after_complete: bool,
    /// It no longer has this protocol.
    moved_on: bool,
    requests: Vec<String>,
    fault: Option<Fault>,
    stopping: bool,
    listed: Vec<String>,
    short_chunks: u8,
    tokens: usize,
}

/// In the place of an address.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Block {
    Reset,
    /// Only one request.
    Blip,
    Silent,
    Page(u16),
}

/// What an address says of itself.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Proof {
    Right,
    OtherKey,
    OtherAddress,
    OldNonce,
}

struct Fake {
    addr: SocketAddr,
    /// After so many requests.
    block: Arc<Mutex<Option<(usize, Block)>>>,
    state: Arc<Mutex<Server>>,
    worker: Option<JoinHandle<()>>,
}

impl Fake {
    fn new(fault: Option<Fault>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Server {
            fault,
            ..Server::default()
        }));
        Self::at(listener, addr, state, Proof::Right)
    }

    /// Another address of the same server, or of a stranger.
    fn beside(&self, proof: Proof) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = match proof {
            Proof::Right => self.state.clone(),
            _ => Default::default(),
        };
        let listed = [self.address(), format!("http://{addr}")];
        self.state.lock().unwrap().listed.extend(listed);
        Self::at(listener, addr, state, proof)
    }

    fn at(
        listener: TcpListener,
        addr: SocketAddr,
        state: Arc<Mutex<Server>>,
        proof: Proof,
    ) -> Self {
        let shared = state.clone();
        let block = Arc::new(Mutex::new(None));
        let blocked = block.clone();
        let worker = thread::spawn(move || {
            let mut silent = Vec::new();
            for connection in listener.incoming() {
                if shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .stopping
                {
                    return;
                }
                let connection = connection.unwrap();
                let mut blocked = blocked.lock().unwrap();
                let now = match &mut *blocked {
                    Some((0, block)) => Some(*block),
                    Some((left, _)) => {
                        *left -= 1;
                        None
                    }
                    None => None,
                };
                if now == Some(Block::Blip) {
                    *blocked = None;
                }
                drop(blocked);
                match now {
                    None => respond(connection, &shared, proof),
                    Some(Block::Reset | Block::Blip) => {}
                    Some(Block::Silent) => silent.push(connection),
                    Some(Block::Page(status)) => page(connection, status),
                }
            }
        });
        Self {
            addr,
            block,
            state,
            worker: Some(worker),
        }
    }

    fn address(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn ways(&self, others: &[&Fake]) -> Arc<Ways> {
        Arc::new(Ways::from(Known {
            main: self.address(),
            key: public(&signer(1)),
            listed: others.iter().map(|other| other.address()).collect(),
            asked_at: crate::history::now(),
            ..Known::default()
        }))
    }

    fn credentials(&self, account: &str) -> Credentials {
        Credentials {
            account: account.into(),
            origin: self.address(),
            server: public(&signer(1)),
            ways: self.ways(&[]),
            token: account.into(),
            live: Arc::new(true.into()),
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stopping = true;
        let _ = TcpStream::connect(self.addr);
        let _ = self.worker.take().unwrap().join();
    }
}

fn signer(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn public(key: &SigningKey) -> String {
    BASE64_STANDARD.encode([b"Ed12345678", &key.verifying_key().to_bytes()[..]].concat())
}

/// As the server does it: `server/src/key.rs`.
fn info(asked: &str, listed: Option<Vec<String>>, proof: Proof) -> Value {
    let (address, nonce) = asked.split_once("&nonce=").unwrap();
    let key = signer(if proof == Proof::OtherKey { 2 } else { 1 });
    let address = match proof {
        Proof::OtherAddress => "https://other.example.test",
        _ => address,
    };
    let nonce = match proof {
        Proof::OldNonce => "AAAAAAAAAAAAAAAAAAAAAA",
        _ => nonce,
    };
    let mut text = format!("papershot-server\n{nonce}\n{address}");
    if let Some(list) = &listed {
        text += &format!("\n{}", list.join("\n"));
    }
    let signature = key.sign(text.as_bytes()).to_bytes();
    let comment = BASE64_STANDARD.encode(key.sign(&signature).to_bytes());
    let signature = BASE64_STANDARD.encode([b"Ed12345678", &signature[..]].concat());
    json!({
        "api": {"min": 1, "max": 1}, "name": "Test", "maxFileBytes": 9, "maxExpiryDays": 7,
        "key": public(&key), "addresses": listed,
        "proof": format!("untrusted comment: \n{signature}\ntrusted comment: \n{comment}\n"),
    })
}

fn page(mut stream: TcpStream, status: u16) {
    let mut request = [0; 4096];
    let _ = stream.read(&mut request);
    let body = "<h1>Not available</h1>";
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Page\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn code(status: u16) -> &'static str {
    match status {
        400 => "unsupported_version",
        401 => "unauthorized",
        404 => "not_found",
        507 => "disk_full",
        _ => "internal",
    }
}

fn respond(mut stream: TcpStream, shared: &Mutex<Server>, proof: Proof) {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut request = line.split_whitespace();
    let method = request.next().unwrap();
    let path = request.next().unwrap();
    let asked = path.strip_prefix("/api/server?address=");
    let path = path.strip_prefix(API).unwrap_or(path);
    let is_list = path.is_empty() || path.starts_with("?before") || path.ends_with("/content");
    let library = (method == "GET" && is_list).then_some(path);
    let (mut length, mut from) = (0, 0);
    let mut authorized = false;
    let (mut token, mut app) = (false, String::new());
    loop {
        let mut header = String::new();
        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
        if header == "\r\n" {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap();
        }
        if name.eq_ignore_ascii_case("authorization") {
            authorized = value.trim() == "Bearer owner@example.test";
            shared.lock().unwrap().tokens += 1;
            token = true;
        }
        if name.eq_ignore_ascii_case("range") {
            let range = value.trim().strip_prefix("bytes=").unwrap();
            from = range.strip_suffix('-').unwrap().parse().unwrap();
        }
        if name.eq_ignore_ascii_case("papershot-app") {
            app = value.trim().into();
        }
    }
    let version = format!("{} {}", std::env::consts::OS, env!("CARGO_PKG_VERSION"));
    assert_eq!(app, if token { version } else { String::new() });
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    if let Some(library) = library.filter(|_| authorized) {
        return write_library(stream, library, from);
    }
    let mut state = shared.lock().unwrap();
    let result = if let Some(asked) = asked {
        let listed = authorized.then(|| state.listed.clone());
        Some((200, info(asked, listed, proof)))
    } else {
        state.requests.push(format!("{method} {path}"));
        match authorized {
            true if state.moved_on => Some((400, Value::Null)),
            true => handle(&mut state, method, path, &body),
            false => Some((401, Value::Null)),
        }
    };
    drop(state);
    let Some((status, response)) = result else {
        return;
    };
    let response = match response {
        Value::Null if status >= 300 => {
            json!({"status": status, "errorMessage": "Refused", "errorCode": code(status)})
        }
        response => response,
    };
    let response = match response {
        Value::Null => String::new(),
        response => response.to_string(),
    };
    write!(stream, "HTTP/1.1 {status} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
}

const FILE: &[u8] = b"a file that takes two connections";

/// Two pages, one of them empty, and a file whose first connection drops.
fn write_library(mut stream: TcpStream, path: &str, from: usize) {
    let row = |id: &str, url: &str| {
        json!({"publicId": id, "url": url, "fileName": "a.png", "contentType": "image/png",
            "sizeBytes": FILE.len(), "sha256": format!("{:x}", Sha256::digest(FILE)),
            "createdAt": 1, "expiresAt": 2})
    };
    let good = "https://example.test/m/1";
    let page = match path {
        "" => json!({"serverNow": 5, "items": [row("First123", good), row("../../ab", good)],
            "next": "7&a", "space": {"usedBytes": 40, "limitBytes": null}}),
        "?before=7%26a" => json!({"serverNow": 5, "items": [], "next": "b"}),
        "?before=b" => {
            json!({"serverNow": 5, "items": [row("Last1234", good), row("Script12", "file:///")]})
        }
        _ => {
            let (status, end) = if from == 0 {
                (200, 9)
            } else {
                (206, FILE.len())
            };
            let head = format!(
                "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\n",
                FILE.len() - from
            );
            let _ = write!(stream, "{head}Connection: close\r\n\r\n");
            let _ = stream.write_all(&FILE[from..end]);
            return;
        }
    };
    let page = page.to_string();
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n", page.len());
    write!(stream, "{head}Connection: close\r\n\r\n{page}").unwrap();
}

#[test]
fn the_library_of_the_server_is_read_whole_and_a_download_is_checked() {
    let fake = Fake::new(None);
    let client = Client::new(fake.credentials(OWNER));
    let list = List::read(&client).unwrap();
    let ids: Vec<_> = list.rows.iter().map(|row| &row.public_id[..]).collect();
    assert_eq!(ids, ["First123", "Last1234"]);
    assert_eq!((list.space.used, list.space.limit), (40, None));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.png");
    let get = |row: &Row| fetch(&client, row, &file, &Default::default(), |_| {});
    get(&list.rows[0]).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), FILE);
    let other = Row {
        sha256: "0".repeat(64),
        ..list.rows[0].clone()
    };
    assert!(matches!(get(&other), Err(Failure::InvalidResponse)));
    let refused = Client::new(fake.credentials("foreign@example.test"));
    assert!(matches!(List::read(&refused), Err(Failure::SignInRequired)));
}

fn handle(server: &mut Server, method: &str, path: &str, body: &[u8]) -> Option<(u16, Value)> {
    let result = match (method, path) {
        ("POST", "") => {
            let request: Value = serde_json::from_slice(body).unwrap();
            assert_eq!(request["expiresInDays"], 7);
            assert_eq!(request["capturedAt"], 3);
            if server.full {
                let (used, limit) = (900, 1000);
                return Some((
                    507,
                    json!({"status": 507, "errorMessage": "Full", "errorCode": "space_limit", "space": {"usedBytes": used, "limitBytes": limit}}),
                ));
            }
            server.size = request["sizeBytes"].as_u64().unwrap() as usize;
            json!({"publicId": ID, "chunkBytes": 64})
        }
        ("PUT", path) if path.ends_with("/poster") => return Some((404, Value::Null)),
        ("PUT", path) => {
            let (id, offset) = path.split_once("/content?offset=").unwrap();
            assert_eq!(&id[1..], ID);
            assert_eq!(offset.parse::<usize>().unwrap(), server.bytes.len());
            assert!(body.len() <= 64 && server.bytes.len() + body.len() <= server.size);
            if server.short_chunks > 0 {
                server.short_chunks -= 1;
                server.fault = Some(Fault::ShortChunk);
            }
            match server.fault.take() {
                Some(Fault::ShortChunk) => {
                    server.bytes.extend(&body[..17]);
                    return None;
                }
                Some(Fault::Status(status)) => return Some((status, Value::Null)),
                Some(Fault::Foreign(status)) => return Some((status, json!("Blocked"))),
                Some(Fault::Paused(arrived, resume)) => {
                    arrived.send(()).unwrap();
                    resume.recv_timeout(WAIT).unwrap();
                    return Some((507, Value::Null));
                }
                None => server.bytes.extend(body),
            }
            json!({"offset": server.bytes.len()})
        }
        ("GET", _) if server.complete && server.lose_replies_after_complete => return None,
        ("GET", _) => json!({"offset": server.bytes.len(), "completed": server.complete}),
        ("POST", _) => {
            assert_eq!(path, format!("/{ID}/complete"));
            assert_eq!(server.bytes.len(), server.size);
            assert_eq!(
                serde_json::from_slice::<Value>(body).unwrap()["sha256"],
                format!("{:x}", Sha256::digest(&server.bytes))
            );
            server.complete = true;
            if std::mem::take(&mut server.lose_complete_reply) || server.lose_replies_after_complete
            {
                return None;
            }
            json!({"publicId": ID, "url": format!("http://example.test/m/{ID}"), "expiresAt": 99_000})
        }
        ("DELETE", "/api/1/device") => return Some((204, Value::Null)),
        ("DELETE", "/Gone1234") => return Some((404, Value::Null)),
        ("DELETE", _) => {
            assert_eq!(&path[1..], ID);
            if server.refuse_delete {
                return Some((401, Value::Null));
            }
            server.bytes.clear();
            server.complete = false;
            server.full = false;
            Value::Null
        }
        _ => panic!("unexpected request {method} {path}"),
    };
    Some((200, result))
}

fn target(output: &Path) -> Target {
    Target {
        output: output.to_owned(),
        output_rev: 1,
        account: OWNER.into(),
    }
}

fn request(output: &Path) -> Order {
    Order::Upload(Request {
        target: target(output),
        captured_at: 3,
        expires_in_days: Some(7),
    })
}

struct Queue {
    orders: Sender<Order>,
    notices: Receiver<Notice>,
}

impl Queue {
    fn start(save: impl FnMut(Save) -> io::Result<bool> + Send + 'static) -> Self {
        let (output, notices) = mpsc::channel();
        let orders = start(
            save,
            |_| Some(b"poster".to_vec()),
            move |notice| output.send(notice).unwrap(),
        )
        .unwrap();
        Self { orders, notices }
    }

    fn send(&self, order: Order) {
        self.orders.send(order).unwrap();
    }

    fn outcome(&self) -> Notice {
        loop {
            let notice = self.notices.recv_timeout(WAIT).unwrap();
            if !matches!(notice, Notice::Progress(..)) {
                return notice;
            }
        }
    }

    fn close(self) {
        drop(self.orders);
        assert_eq!(
            self.notices.recv_timeout(WAIT).unwrap_err(),
            RecvTimeoutError::Disconnected
        );
    }
}

#[test]
fn cancelling_a_failed_inflight_chunk_deletes_the_upload() {
    let (arrived, in_flight) = mpsc::channel();
    let (resume, reply) = mpsc::channel();
    let fake = Fake::new(Some(Fault::Paused(arrived, reply)));
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, [0; 128]).unwrap();
    let queue = Queue::start(|_| panic!("a cancelled upload must not be saved"));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(&output));
    in_flight.recv_timeout(WAIT).unwrap();
    queue.send(Order::Cancel(target(&output)));
    resume.send(()).unwrap();
    assert!(matches!(
        queue.outcome(),
        Notice::Failed(_, Failure::Cancelled)
    ));
    queue.close();
    assert_eq!(
        fake.state.lock().unwrap().requests,
        [
            "POST ",
            &format!("PUT /{ID}/content?offset=0"),
            &format!("DELETE /{ID}"),
        ]
    );
}

#[test]
fn offline_and_other_accounts_make_no_requests_and_failure_does_not_retry() {
    let fake = Fake::new(Some(Fault::Status(507)));
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, [0; 128]).unwrap();
    let queue = Queue::start(|_| panic!("failed uploads must not be saved"));
    queue.send(request(&output));
    assert!(matches!(
        queue.outcome(),
        Notice::Failed(_, Failure::SignInRequired)
    ));
    queue.send(Order::SignIn(Some(
        fake.credentials("foreign@example.test"),
    )));
    queue.send(request(&output));
    assert!(matches!(
        queue.outcome(),
        Notice::Failed(_, Failure::OtherAccount)
    ));
    assert!(fake.state.lock().unwrap().requests.is_empty());
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(&output));
    assert!(matches!(
        queue.outcome(),
        Notice::Failed(_, Failure::Refused(service::Code::DiskFull))
    ));
    queue.close();
    assert_eq!(
        fake.state.lock().unwrap().requests,
        [
            "POST ",
            &format!("PUT /{ID}/content?offset=0"),
            &format!("DELETE /{ID}")
        ]
    );
}

#[test]
fn without_room_nothing_is_sent_and_the_numbers_are_told() {
    let fake = Fake::new(None);
    fake.state.lock().unwrap().full = true;
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, [0; 128]).unwrap();
    let queue = Queue::start(|_| panic!("failed uploads must not be saved"));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(&output));
    assert!(matches!(
        queue.outcome(),
        Notice::Failed(
            _,
            Failure::Full {
                used: 900,
                limit: 1000,
                needed: 128
            }
        )
    ));
    queue.close();
    assert_eq!(fake.state.lock().unwrap().requests, ["POST "]);
}

#[test]
fn an_upload_that_broke_off_gives_its_place_to_the_next_one() {
    let fake = Fake::new(Some(Fault::Foreign(502)));
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, [0; 32]).unwrap();
    let queue = Queue::start(|_| Ok(true));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(&output));
    assert!(matches!(
        queue.outcome(),
        Notice::Failed(_, Failure::Foreign(502))
    ));
    fake.state.lock().unwrap().full = true;
    queue.send(request(&output));
    assert!(matches!(queue.outcome(), Notice::LinkReady(..)));
}

#[test]
fn only_a_refusal_of_the_server_ends_the_sign_in() {
    let fake = Fake::new(None);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, [0; 32]).unwrap();
    let queue = Queue::start(|_| Ok(true));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    for fault in [Fault::Foreign(401), Fault::Status(401)] {
        fake.state.lock().unwrap().fault = Some(fault);
        queue.send(request(&output));
        let Notice::Failed(_, failure) = queue.outcome() else {
            panic!("a link without an upload");
        };
        let requests = fake.state.lock().unwrap().requests.len();
        queue.send(request(&output));
        let next = queue.outcome();
        if matches!(failure, Failure::Foreign(401)) {
            assert!(matches!(next, Notice::LinkReady(..)));
            fake.state.lock().unwrap().bytes.clear();
        } else {
            assert!(matches!(failure, Failure::SignInRequired));
            assert_eq!(fake.state.lock().unwrap().requests.len(), requests);
        }
    }
    queue.close();
}

#[test]
fn dropped_chunk_resumes_at_acknowledged_offset_and_only_current_output_gets_link() {
    for edited in [false, true] {
        let fake = Fake::new(Some(Fault::ShortChunk));
        fake.state.lock().unwrap().lose_complete_reply = !edited;
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("capture.png");
        let bytes: Vec<u8> = (0..150).collect();
        std::fs::write(&output, &bytes).unwrap();
        let meta_path = dir.path().join("meta.json");
        let mut meta: Meta =
            serde_json::from_str(include_str!("../../testdata/meta.json")).unwrap();
        meta.rev = 1;
        meta.output_rev = 1;
        meta.uploads.clear();
        meta.save(&meta_path).unwrap();
        let queue = Queue::start({
            let meta_path = meta_path.clone();
            let state = fake.state.clone();
            move |change: Save| {
                assert!(state.lock().unwrap().complete);
                let mut meta = Meta::load(&meta_path)?;
                if edited {
                    meta.rev = 2;
                    meta.output_rev = 2;
                    meta.save(&meta_path)?;
                }
                if !change.apply(&mut meta) {
                    return Ok(false);
                }
                meta.save(&meta_path)?;
                Ok(true)
            }
        });
        queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
        queue.send(request(&output));
        let notice = queue.outcome();
        queue.close();
        let state = fake.state.lock().unwrap();
        assert_eq!(
            &state.requests[..4],
            [
                "POST ",
                &format!("PUT /{ID}/content?offset=0"),
                &format!("GET /{ID}"),
                &format!("PUT /{ID}/content?offset=17")
            ]
        );
        let saved = Meta::load(&meta_path).unwrap();
        if edited {
            assert!(matches!(notice, Notice::Failed(_, Failure::StaleOutput)));
            assert!(saved.uploads.is_empty());
            assert!(!state.complete);
            assert_eq!(state.requests.last().unwrap(), &format!("DELETE /{ID}"));
        } else {
            let Notice::LinkReady(target, upload) = notice else {
                panic!("unexpected notice {notice:?}");
            };
            assert_eq!(target.output_rev, 1);
            assert_eq!(upload.url, format!("http://example.test/m/{ID}"));
            assert_eq!(saved.uploads, [upload]);
            assert!(state.complete);
            assert_eq!(state.bytes, bytes);
            assert!(state.requests.ends_with(&[
                format!("POST /{ID}/complete"),
                format!("GET /{ID}"),
                format!("POST /{ID}/complete"),
            ]));
        }
    }
}

#[test]
fn a_video_gets_its_link_from_a_server_that_takes_no_posters() {
    let fake = Fake::new(None);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("recording.mp4");
    std::fs::write(&output, [0; 32]).unwrap();
    let queue = Queue::start(|_| Ok(true));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(&output));
    assert!(matches!(queue.outcome(), Notice::LinkReady(..)));
    queue.close();
    let state = fake.state.lock().unwrap();
    assert_eq!(
        state.requests[2..],
        [format!("PUT /{ID}/poster"), format!("POST /{ID}/complete")]
    );
    assert!(service::valid_public_id("AAAAAAAAAAAAAAAAAAAA-_"));
}

/// The next edit may be a redaction: a file left online must not go unnoticed.
#[test]
fn a_published_upload_that_is_not_kept_is_deleted_once_or_reported() {
    for refuse_delete in [false, true] {
        let fake = Fake::new(None);
        {
            let mut state = fake.state.lock().unwrap();
            state.refuse_delete = refuse_delete;
            state.lose_replies_after_complete = !refuse_delete;
        }
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("capture.png");
        std::fs::write(&output, [0; 32]).unwrap();
        let queue = Queue::start(move |_| {
            assert!(refuse_delete, "cannot save without the completion reply");
            Err(io::ErrorKind::StorageFull.into())
        });
        queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
        queue.send(request(&output));
        let Notice::Failed(_, failure) = queue.outcome() else {
            panic!("a link to a dropped upload");
        };
        let expected = if refuse_delete {
            matches!(failure, Failure::MayBeOnline(_))
        } else {
            matches!(failure, Failure::Network)
        };
        assert!(
            expected,
            "delete refused: {refuse_delete}, failure: {failure:?}"
        );
        queue.close();
        let state = fake.state.lock().unwrap();
        assert_eq!(state.complete, refuse_delete);
        assert_eq!(
            state
                .requests
                .iter()
                .filter(|r| r.starts_with("DELETE"))
                .count(),
            1
        );
    }
}

#[test]
fn only_links_of_this_account_are_deleted_and_a_failure_leaves_them() {
    let fake = Fake::new(None);
    let link = |account: &str, server: String| Upload {
        account: account.into(),
        server,
        public_id: ID.into(),
        url: format!("http://example.test/m/{ID}"),
        output_rev: 1,
        expires_at: 0,
    };
    let own = link(OWNER, public(&signer(1)));
    let others = [
        link("other@example.test", public(&signer(1))),
        link(OWNER, public(&signer(2))),
    ];
    let queue = Queue::start(|_| panic!("nothing to save"));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    let delete = |links: Vec<Upload>| {
        let (answer, answered) = mpsc::channel();
        let done = Box::new(move |left, why| answer.send((left, why)).unwrap());
        queue.send(Order::Delete(links, done));
        answered.recv_timeout(WAIT).unwrap()
    };
    let (left, why) = delete(others.iter().chain([&own]).cloned().collect());
    assert_eq!(left, others);
    assert!(matches!(why, Some(Failure::OtherAccount)));
    let requests = || std::mem::take(&mut fake.state.lock().unwrap().requests);
    assert_eq!(requests(), [format!("DELETE /{ID}")]);

    let mut gone = own.clone();
    gone.public_id = "Gone1234".into();
    gone.expires_at = 1;
    let (left, why) = delete(vec![gone]);
    assert!(left.is_empty() && why.is_none(), "not there: deleted");
    assert_eq!(requests(), ["DELETE /Gone1234"]);

    for block in [Block::Reset, Block::Page(200)] {
        *fake.block.lock().unwrap() = Some((0, block));
        let (left, why) = delete(vec![own.clone(), own.clone()]);
        assert_eq!((left.len(), requests().len()), (2, 0), "{block:?}");
        assert!(matches!(
            why,
            Some(Failure::Network | Failure::Foreign(200))
        ));
    }
    *fake.block.lock().unwrap() = None;
    fake.state.lock().unwrap().moved_on = true;
    let (left, why) = delete(vec![own.clone()]);
    assert_eq!(
        left,
        std::slice::from_ref(&own),
        "nothing says that it is gone"
    );
    assert_eq!(why.unwrap().message(), server::NEWER);
    fake.state.lock().unwrap().moved_on = false;
    fake.state.lock().unwrap().refuse_delete = true;
    let (left, why) = delete(vec![own.clone()]);
    assert_eq!(left, [own]);
    assert!(matches!(why, Some(Failure::SignInRequired)));
    queue.close();
}

#[test]
fn sign_out_drops_queued_uploads_and_a_later_sign_in_revives_none() {
    let (arrived, in_flight) = mpsc::channel();
    let (resume, reply) = mpsc::channel();
    let fake = Fake::new(Some(Fault::Paused(arrived, reply)));
    let dir = tempfile::tempdir().unwrap();
    let outputs = ["active.png", "queued.png", "signed-out.png"].map(|name| dir.path().join(name));
    for output in &outputs {
        std::fs::write(output, [0; 32]).unwrap();
    }
    let [active, queued, signed_out] = &outputs;
    let queue = Queue::start(|_| panic!("nothing is left to save"));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(active));
    in_flight.recv_timeout(WAIT).unwrap();
    queue.send(request(queued));
    queue.send(Order::SignIn(None));
    queue.send(request(signed_out));
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    resume.send(()).unwrap();
    let mut failures = [(); 3].map(|()| match queue.outcome() {
        Notice::Failed(target, failure) => (target.output, format!("{failure:?}")),
        notice => panic!("unexpected notice {notice:?}"),
    });
    queue.close();
    failures.sort();
    assert_eq!(
        failures,
        [
            (active.clone(), "SessionChanged".to_owned()),
            (queued.clone(), "SessionChanged".to_owned()),
            (signed_out.clone(), "SignInRequired".to_owned()),
        ]
    );
    // The active one gives its place back.
    let requests = &fake.state.lock().unwrap().requests;
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2], format!("DELETE /{ID}"));
}

#[test]
fn the_server_forgets_the_device_after_an_upload_is_deleted_with_its_token() {
    let (saving, in_save) = mpsc::channel();
    let (resume, saved) = mpsc::channel();
    let fake = Fake::new(None);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, [0; 32]).unwrap();
    let queue = Queue::start(move |_| {
        saving.send(()).unwrap();
        saved.recv_timeout(WAIT).unwrap();
        Ok(false)
    });
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(&output));
    in_save.recv_timeout(WAIT).unwrap();
    queue.send(Order::Disconnect);
    resume.send(()).unwrap();
    assert!(matches!(queue.outcome(), Notice::Failed(..)));
    let device = "DELETE /api/1/device".to_owned();
    let requests = || fake.state.lock().unwrap().requests.clone();
    let since = std::time::Instant::now();
    while !requests().contains(&device) && since.elapsed() < WAIT {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(requests().ends_with(&[format!("DELETE /{ID}"), device]));
    queue.close();
}

#[test]
fn sign_out_during_the_save_keeps_the_upload_and_says_it_may_be_online() {
    let (saving, in_save) = mpsc::channel();
    let (resume, saved) = mpsc::channel();
    let fake = Fake::new(None);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, [0; 32]).unwrap();
    let queue = Queue::start(move |_| {
        saving.send(()).unwrap();
        saved.recv_timeout(WAIT).unwrap();
        Ok(true)
    });
    queue.send(Order::SignIn(Some(fake.credentials(OWNER))));
    queue.send(request(&output));
    in_save.recv_timeout(WAIT).unwrap();
    queue.send(Order::Cancel(target(&output)));
    queue.send(Order::SignIn(None));
    resume.send(()).unwrap();
    assert!(matches!(
        queue.outcome(),
        Notice::Failed(_, Failure::MayBeOnline(_))
    ));
    queue.close();
    assert!(fake.state.lock().unwrap().complete);
}

/// Against the real server: `server/scripts/client-test.sh`.
#[test]
#[ignore]
fn a_real_server_takes_an_upload_in_several_chunks() {
    let base_url = std::env::var("PAPERSHOT_TEST_SERVER").unwrap();
    // The proof is of the real key, over the list too.
    let key = ways::identify(&base_url, WAIT).unwrap().key;
    let credentials = || Credentials {
        account: OWNER.into(),
        origin: base_url.clone(),
        server: key.clone(),
        ways: Arc::new(Ways::from(Known {
            main: base_url.clone(),
            key: key.clone(),
            ..Known::default()
        })),
        token: std::env::var("PAPERSHOT_TEST_TOKEN").unwrap(),
        live: Arc::new(true.into()),
    };
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture é.png");
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.resize(9 * 1024 * 1024 + 5, 7);
    std::fs::write(&output, &bytes).unwrap();
    let order = || {
        Order::Upload(Request {
            target: target(&output),
            captured_at: 3,
            expires_in_days: Some(7),
        })
    };

    let ways = credentials().ways;
    ways.refresh(&key, &credentials().token);
    assert!(!ways.is_due());
    ways.set_own(vec!["https://two.example.test".into()]);
    assert_eq!(ways.reach(), base_url);

    let queue = Queue::start(|_| Ok(true));
    queue.send(Order::SignIn(Some(credentials())));
    queue.send(order());
    let Notice::LinkReady(_, upload) = queue.outcome() else {
        panic!("no link");
    };
    queue.close();
    let get = |url: &str| service::agent(WAIT).get(url).call().unwrap();
    let file = upload.url.replace("/m/", "/f/");
    let read = |url: &str| {
        let mut response = get(url);
        let body = response.body_mut().with_config().limit(20 << 20);
        body.read_to_vec().unwrap()
    };
    assert!(read(&file) == bytes);

    let client = Client::new(credentials());
    let list = List::read(&client).unwrap();
    let row = &list.rows[0];
    assert_eq!((&row.public_id, &row.url), (&upload.public_id, &upload.url));
    assert_eq!(row.expires_at, upload.expires_at);
    let hash = format!("{:x}", Sha256::digest(&bytes));
    assert_eq!(row.sha256, hash);
    let back = dir.path().join("back.png");
    fetch(&client, row, &back, &Default::default(), |_| {}).unwrap();
    assert!(std::fs::read(&back).unwrap() == bytes);

    let queue = Queue::start(|_| Ok(true));
    queue.send(Order::SignIn(Some(credentials())));
    let (answer, answered) = mpsc::channel();
    let done = Box::new(move |left: Vec<Upload>, _| answer.send(left).unwrap());
    queue.send(Order::Delete(vec![upload.clone()], done));
    assert!(answered.recv_timeout(WAIT).unwrap().is_empty());
    assert_eq!(get(&upload.url).status(), 404);
    queue.close();

    // Dropped after it was published: the client deletes it.
    let (published, link) = mpsc::channel();
    let queue = Queue::start(move |save: Save| {
        published.send(save.upload.url).unwrap();
        Ok(false)
    });
    queue.send(Order::SignIn(Some(credentials())));
    queue.send(order());
    let notice = queue.outcome();
    assert!(matches!(notice, Notice::Failed(_, Failure::StaleOutput)));
    assert_eq!(get(&link.recv().unwrap()).status(), 404);
    queue.close();
}

/// Uploads 150 bytes over `ways`.
fn upload_over(fake: &Fake, ways: &Arc<Ways>) -> Notice {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("capture.png");
    std::fs::write(&output, (0..150).collect::<Vec<u8>>()).unwrap();
    let queue = Queue::start(|_| Ok(true));
    queue.send(Order::SignIn(Some(Credentials {
        ways: ways.clone(),
        ..fake.credentials(OWNER)
    })));
    queue.send(request(&output));
    let notice = queue.outcome();
    queue.close();
    notice
}

#[test]
fn an_upload_goes_over_on_every_kind_of_block_and_not_on_a_refusal() {
    for block in [
        Block::Reset,
        Block::Silent,
        Block::Page(200),
        Block::Page(401),
        Block::Page(403),
    ] {
        let fake = Fake::new(None);
        let reserve = fake.beside(Proof::Right);
        let ways = fake.ways(&[&reserve]);
        // After the proof.
        *fake.block.lock().unwrap() = Some((1, block));
        let Notice::LinkReady(_, upload) = upload_over(&fake, &ways) else {
            panic!("no link: {block:?}");
        };
        assert_eq!(upload.server, public(&signer(1)));
        assert_eq!(ways.known().via, Some(reserve.address()));
        // At once the next time.
        fake.state.lock().unwrap().bytes.clear();
        assert!(matches!(upload_over(&fake, &ways), Notice::LinkReady(..)));
        // The main one is asked again after an hour, before the upload.
        assert_eq!(ways.ready(&public(&signer(1))).unwrap(), reserve.address());
        let later = Ways::from(Known {
            blocked_at: 0,
            ..ways.known()
        });
        *fake.block.lock().unwrap() = None;
        assert_eq!(later.ready(&public(&signer(1))).unwrap(), fake.address());
        assert_eq!(later.known().via, None);
    }
    for status in [401, 500, 507] {
        let fake = Fake::new(Some(Fault::Status(status)));
        let reserve = fake.beside(Proof::Right);
        let ways = fake.ways(&[&reserve]);
        assert!(matches!(upload_over(&fake, &ways), Notice::Failed(..)));
        assert_eq!(ways.known().via, None);
    }
}

#[test]
fn a_stranger_at_a_reserve_address_gets_no_token() {
    for proof in [Proof::OtherKey, Proof::OtherAddress, Proof::OldNonce] {
        let fake = Fake::new(None);
        let stranger = fake.beside(proof);
        *fake.block.lock().unwrap() = Some((0, Block::Reset));
        // Once as the next address, once as the one in use when the stranger got it.
        for via in [None, Some(stranger.address())] {
            let ways = Arc::new(Ways::from(Known {
                via,
                ..fake.ways(&[&stranger]).known()
            }));
            assert!(matches!(upload_over(&fake, &ways), Notice::Failed(..)));
            ways.refresh(&public(&signer(1)), OWNER);
        }
        let state = stranger.state.lock().unwrap();
        assert_eq!((state.tokens, state.requests.len()), (0, 0), "{proof:?}");
    }
}

#[test]
fn a_server_is_known_by_its_key_only_with_a_proof_of_its_address() {
    let fake = Fake::new(None);
    let key = |fake: &Fake| ways::identify(&fake.address(), WAIT).map(|info| info.key);
    assert_eq!(key(&fake), Ok(public(&signer(1))));
    // Who shows the key of another server would get the token for it.
    for proof in [Proof::OtherAddress, Proof::OldNonce] {
        assert!(key(&fake.beside(proof)).is_err(), "{proof:?}");
    }
    assert_eq!(key(&fake.beside(Proof::OtherKey)), Ok(public(&signer(2))));
}

/// The person changes the server or the account while many links are being deleted.
#[test]
fn a_job_ends_with_its_server_and_its_sign_in_and_takes_nothing_to_the_next_ones() {
    let fake = Fake::new(None);
    let next = fake.beside(Proof::OtherKey);
    let link = |id: &str| Upload {
        account: OWNER.into(),
        server: public(&signer(1)),
        public_id: id.into(),
        url: String::new(),
        output_rev: 1,
        expires_at: 1,
    };
    // The next server does not know the second one: that would mean it is deleted.
    let links = [link(ID), link("Gone1234")];
    for switched in [true, false] {
        let credentials = fake.credentials(OWNER);
        let client = Client::new(credentials.clone());
        let (left, why) = delete(&client, links[..1].to_vec());
        assert!(left.is_empty(), "{why:?}");
        if switched {
            let ways = &credentials.ways;
            ways.enter(&next.address(), &public(&signer(2)));
            ways.refresh(&public(&signer(1)), OWNER);
            assert!(!client.go_over());
        } else {
            credentials.live.store(false, Ordering::Relaxed);
        }
        let (left, why) = delete(&client, links[1..].to_vec());
        assert_eq!(left, links[1..], "{why:?}");
        assert!(matches!(why, Some(Failure::SessionChanged)));
        assert!(matches!(List::read(&client), Err(Failure::SessionChanged)));
        assert_eq!(next.state.lock().unwrap().tokens, 0);
        let requests = std::mem::take(&mut fake.state.lock().unwrap().requests);
        assert_eq!(requests, [format!("DELETE /{ID}")]);
    }
}

/// Its name lapsed, and its buyer has the certificate for it.
#[test]
fn the_main_address_gets_no_token_before_it_has_proved_itself() {
    for proof in [Proof::OtherKey, Proof::OtherAddress, Proof::OldNonce] {
        let fake = Fake::new(None);
        let main = fake.beside(proof);
        let ways = |others: &[&Fake]| {
            Arc::new(Ways::from(Known {
                main: main.address(),
                asked_at: 0,
                ..fake.ways(others).known()
            }))
        };
        let alone = ways(&[]);
        let Notice::Failed(_, why) = upload_over(&fake, &alone) else {
            panic!("a link from a stranger");
        };
        // One with a key of its own is a server that knows nobody.
        let anew = matches!(why, Failure::SignInRequired);
        assert_eq!(anew, proof == Proof::OtherKey, "{why:?}");
        assert!(anew || why.message().contains("different address"));
        alone.refresh(&public(&signer(1)), OWNER);
        assert!(alone.is_due());

        let ways = ways(&[&fake]);
        assert!(matches!(upload_over(&fake, &ways), Notice::LinkReady(..)));
        assert_eq!(ways.known().via, Some(fake.address()));
        assert_eq!(main.state.lock().unwrap().tokens, 0, "{proof:?}");
    }
}

#[test]
fn an_upload_goes_on_where_it_was_under_another_address() {
    // Blocked after the first chunk, or most of each chunk is swallowed; the network of the user
    // failed for a moment, at the start or later.
    for (short_chunks, block, offset, goes_over) in [
        (0, Some((3, Block::Reset)), 64, true),
        (2, None, 34, true),
        (1, None, 17, false),
        (0, Some((0, Block::Blip)), 64, false),
        (0, Some((3, Block::Blip)), 64, false),
    ] {
        let fake = Fake::new(None);
        fake.state.lock().unwrap().short_chunks = short_chunks;
        let reserve = fake.beside(Proof::Right);
        let ways = fake.ways(&[&reserve]);
        *fake.block.lock().unwrap() = block;
        assert!(matches!(upload_over(&fake, &ways), Notice::LinkReady(..)));
        assert_eq!(ways.known().via, goes_over.then(|| reserve.address()));
        let state = fake.state.lock().unwrap();
        assert_eq!(state.bytes, (0..150).collect::<Vec<u8>>());
        let created = state.requests.iter().filter(|line| *line == "POST ");
        assert_eq!(created.count(), 1);
        assert!(
            state
                .requests
                .contains(&format!("PUT /{ID}/content?offset={offset}"))
        );
    }
}

#[test]
fn an_upload_that_creeps_ends_when_no_other_address_answers() {
    let fake = Fake::new(None);
    let reserve = fake.beside(Proof::Right);
    fake.state.lock().unwrap().short_chunks = 9;
    *reserve.block.lock().unwrap() = Some((0, Block::Reset));
    let notice = upload_over(&fake, &fake.ways(&[&reserve]));
    assert!(matches!(notice, Notice::Failed(_, Failure::Network)));
    assert_eq!(fake.state.lock().unwrap().bytes.len(), 2 * 17);
}

#[test]
fn the_list_of_the_server_is_kept_and_only_its_main_address_brings_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("reserve.json");
    let fake = Fake::new(None);
    let reserve = fake.beside(Proof::Right);
    fake.state.lock().unwrap().listed = vec![fake.address(), reserve.address()];
    let load = || Ways::load(file.clone(), Some(&fake.address()), "", vec![]);
    let first = load();
    first.meet(&fake.address()).unwrap();
    first.refresh(&public(&signer(1)), OWNER);
    let known = load().known();
    assert_eq!(known.listed, [reserve.address()]);
    assert_eq!(known.key, public(&signer(1)));
    assert!(!load().is_due());

    // A stranger at the address in use offers a list and a key of its own.
    let stranger = fake.beside(Proof::OtherKey);
    stranger.state.lock().unwrap().listed = vec![stranger.address()];
    fake.state.lock().unwrap().listed = vec![fake.address(), reserve.address()];
    *fake.block.lock().unwrap() = Some((0, Block::Reset));
    let ways = Ways::from(Known {
        via: Some(stranger.address()),
        own: vec![stranger.address()],
        ..load().known()
    });
    ways.refresh(&public(&signer(1)), OWNER);
    assert_eq!(stranger.state.lock().unwrap().tokens, 0);
    assert_eq!(ways.known().listed, known.listed);
    assert_eq!(ways.known().key, known.key);

    // Another server has other addresses.
    let other = Ways::load(file, Some("https://other.example.test"), "", vec![]);
    assert!(!other.has_reserve());
}
