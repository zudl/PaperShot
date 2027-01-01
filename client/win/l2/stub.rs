use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use ed25519_dalek::{Signer, SigningKey};

pub const TOKEN: &str = "l2-token";
/// As the app keeps its account.
pub const DEVICE: &str = r#"{"token":"l2-token","accountId":"l2","email":"l2@example.test"}"#;

#[derive(Default)]
struct State {
    uploads: Vec<(Vec<u8>, bool)>,
    /// Of the last video.
    poster: Option<Vec<u8>>,
    refuses: bool,
    /// The browser was at `/connect`, its code is not used yet.
    agreed: bool,
    sign_ins: usize,
}

#[derive(Clone)]
pub struct Stub {
    pub base: String,
    state: Arc<Mutex<State>>,
}

/// Another body is taken for a page in the place of the server.
fn refusal(status: u16) -> (u16, String) {
    let code = if status == 401 {
        "unauthorized"
    } else {
        "not_found"
    };
    (
        status,
        format!(r#"{{"status":{status},"errorCode":"{code}","errorMessage":""}}"#),
    )
}

fn signer() -> SigningKey {
    SigningKey::from_bytes(&[1; 32])
}

/// Which server it is: links and the sign-in are bound to that.
pub fn key() -> String {
    let public = signer().verifying_key().to_bytes();
    BASE64_STANDARD.encode([b"Ed12345678", &public[..]].concat())
}

/// As the server does it: `server/src/key.rs`.
fn info(request: &str) -> Option<String> {
    let asked = request.strip_prefix("GET /api/server?address=")?;
    let (address, nonce) = asked.split(' ').next()?.split_once("&nonce=")?;
    let text = format!("papershot-server\n{nonce}\n{address}");
    let signature = signer().sign(text.as_bytes()).to_bytes();
    let comment = BASE64_STANDARD.encode(signer().sign(&signature).to_bytes());
    let signature = BASE64_STANDARD.encode([b"Ed12345678", &signature[..]].concat());
    let proof = format!(r"untrusted comment: \n{signature}\ntrusted comment: \n{comment}\n");
    let key = key();
    Some(format!(
        r#"{{"api":{{"min":1,"max":1}},"name":"l2","maxFileBytes":1073741824,"maxExpiryDays":30,"key":"{key}","proof":"{proof}"}}"#
    ))
}

/// Where the browser goes once the user has agreed.
fn back(request: &str) -> Option<String> {
    let query = request.strip_prefix("GET /connect?")?.split(' ').next()?;
    let value = |name: &str| {
        let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
        pairs.find(|(key, _)| *key == name).map(|(_, value)| value)
    };
    let (port, state) = (value("port")?, value("state")?);
    Some(format!("http://127.0.0.1:{port}/?state={state}&code=l2"))
}

impl Stub {
    pub fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let stub = Self {
            base: format!("http://{}", listener.local_addr()?),
            state: Arc::default(),
        };
        let serving = stub.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let serving = serving.clone();
                // A browser also opens connections it says nothing on.
                thread::spawn(move || serving.answer(stream));
            }
        });
        Ok(stub)
    }

    pub fn refuse(&self, refuses: bool) {
        self.state.lock().unwrap().refuses = refuses;
    }

    pub fn sign_ins(&self) -> usize {
        self.state.lock().unwrap().sign_ins
    }

    pub fn published(&self, link: &str) -> Option<Vec<u8>> {
        let id = link.strip_prefix(&self.base)?.strip_prefix("/m/")?;
        let state = self.state.lock().unwrap();
        let (bytes, done) = state.uploads.get(id.parse::<usize>().ok()?)?;
        done.then(|| bytes.clone())
    }

    pub fn poster(&self) -> Option<Vec<u8>> {
        self.state.lock().unwrap().poster.clone()
    }

    fn answer(&self, stream: TcpStream) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream);
        let (mut request, mut length, mut known) = (String::new(), 0, false);
        reader.read_line(&mut request)?;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let Some((name, value)) = line.trim_end().split_once(": ") else {
                break;
            };
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.parse().unwrap_or(0),
                "authorization" => known = value == format!("Bearer {TOKEN}"),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        if let Some(back) = back(&request) {
            self.state.lock().unwrap().agreed = true;
            return write!(
                reader.get_mut(),
                "HTTP/1.1 303 -\r\nLocation: {back}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        let (status, answer) = self.route(request.trim_end(), body, known);
        write!(
            reader.get_mut(),
            "HTTP/1.1 {status} -\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        )
    }

    fn route(&self, request: &str, body: Vec<u8>, known: bool) -> (u16, String) {
        if let Some(info) = info(request) {
            return (200, info);
        }
        let mut state = self.state.lock().unwrap();
        if request.starts_with("POST /api/1/token ") {
            if !std::mem::take(&mut state.agreed) {
                return refusal(401);
            }
            state.sign_ins += 1;
            return (200, DEVICE.into());
        }
        if !known || state.refuses {
            return refusal(401);
        }
        let mut words = request.split(' ');
        let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let Some(path) = path.strip_prefix("/api/1/media") else {
            return refusal(404);
        };
        if path.is_empty() && method == "GET" {
            let list = r#"{"serverNow":1,"items":[],"space":{"usedBytes":0,"limitBytes":null}}"#;
            return (200, list.into());
        }
        if path.is_empty() {
            state.uploads.push((Vec::new(), false));
            let id = state.uploads.len() - 1;
            let chunk = 16 << 20;
            return (
                200,
                format!(r#"{{"publicId":"{id:022}","chunkBytes":{chunk}}}"#),
            );
        }
        if method == "PUT" && path.ends_with("/poster") {
            state.poster = Some(body);
            return (204, String::new());
        }
        let id = path.trim_start_matches('/');
        let id = id.split(['/', '?']).next().unwrap_or("");
        let base = &self.base;
        let Some((bytes, done)) = id
            .parse::<usize>()
            .ok()
            .and_then(|index| state.uploads.get_mut(index))
        else {
            return refusal(404);
        };
        match method {
            "PUT" => bytes.extend(body),
            "POST" => {
                *done = true;
                let expires = u64::MAX >> 12;
                return (
                    200,
                    format!(r#"{{"url":"{base}/m/{id}","expiresAt":{expires}}}"#),
                );
            }
            "DELETE" => {
                *done = false;
                return (204, String::new());
            }
            _ => {}
        }
        (
            200,
            format!(r#"{{"offset":{},"completed":{done}}}"#, bytes.len()),
        )
    }
}
