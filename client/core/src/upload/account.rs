use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::service::Code;
use super::ways::Ways;
use super::{Credentials, Failure, service};
use crate::brand::NAME;
use crate::keymap::Platform;

const DEADLINE: Duration = Duration::from_secs(5 * 60);
const WAIT: Duration = Duration::from_millis(50);
/// Of a computer; the server cuts there too.
const NAME_LENGTH: usize = 64;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub token: String,
    /// Says nothing here; links are bound to it.
    pub account_id: String,
    /// Only to be shown.
    pub email: String,
}

impl Device {
    pub fn credentials(&self, origin: String, server: String, ways: Arc<Ways>) -> Credentials {
        Credentials {
            account: self.account_id.clone(),
            origin,
            server,
            ways,
            token: self.token.clone(),
            live: Arc::new(true.into()),
        }
    }

    pub fn valid(&self) -> bool {
        let all = [&self.token, &self.account_id, &self.email];
        all.iter().all(|text| !text.trim().is_empty())
    }

    /// For a store that keeps bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("only text")
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok().filter(Self::valid)
    }
}

pub struct Connect {
    listener: TcpListener,
    base: String,
    state: String,
    verifier: String,
    computer: Option<String>,
    deadline: Instant,
}

impl Connect {
    /// `computer`: its name. It goes with the code and never into the address, which stays in the history
    /// of the browser and in logs.
    pub fn bind(
        base: String,
        platform: Platform,
        computer: Option<String>,
    ) -> io::Result<(Self, String)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let mut secrets = [[0; 32]; 2];
        getrandom::fill(secrets.as_flattened_mut())?;
        let [state, verifier] = secrets.map(|bytes| BASE64_URL_SAFE_NO_PAD.encode(bytes));
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let url = format!(
            "{base}/connect?port={port}&state={state}&challenge={challenge}&device={}",
            utf8_percent_encode(&format!("{NAME} for {}", platform.name()), NON_ALPHANUMERIC)
        );
        Ok((
            Self {
                listener,
                base,
                state,
                verifier,
                computer,
                deadline: Instant::now() + DEADLINE,
            },
            url,
        ))
    }

    pub fn wait(self, cancel: Receiver<()>) -> Result<Device, &'static str> {
        let Self {
            listener,
            base,
            state,
            verifier,
            computer,
            deadline,
        } = self;
        let code = loop {
            if !matches!(cancel.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                return Err("Connection cancelled.");
            }
            if Instant::now() >= deadline {
                return Err("Connection timed out. Try again.");
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    if let Some(code) = callback(&mut stream, &state, deadline) {
                        break code;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if cancel.recv_timeout(WAIT) != Err(RecvTimeoutError::Timeout) {
                        return Err("Connection cancelled.");
                    }
                }
                Err(_) => return Err("Could not receive the browser connection."),
            }
        };
        drop(listener);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Connection timed out. Try again.");
        }
        if !matches!(cancel.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
            return Err("Connection cancelled.");
        }
        let result = exchange(
            &base,
            &code,
            &verifier,
            computer.as_deref(),
            remaining.min(Duration::from_secs(15)),
        );
        match result {
            Ok(device) => Ok(device),
            Err(Failure::Network) => Err("Could not reach the server. Try again."),
            Err(Failure::Refused(Code::Unauthorized)) => Err("Connection code expired. Try again."),
            Err(_) => Err("The server could not connect this device. Try again."),
        }
    }
}

fn callback(stream: &mut TcpStream, state: &str, deadline: Instant) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    let deadline = deadline.min(Instant::now() + Duration::from_secs(1));
    let mut buffer = [0; 8192];
    let mut used = 0;
    let request = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || used == buffer.len() {
            return None;
        }
        stream.set_read_timeout(Some(remaining)).ok()?;
        let count = stream.read(&mut buffer[used..]).ok()?;
        if count == 0 {
            return None;
        }
        used += count;
        if buffer[..used].windows(4).any(|w| w == b"\r\n\r\n") {
            break std::str::from_utf8(&buffer[..used]).ok()?;
        }
    };
    let code = callback_code(request, state);
    let (status, body) = if code.is_some() {
        (
            "200 OK",
            concat!("Return to ", env!("APP_NAME"), " to finish connecting."),
        )
    } else {
        ("400 Bad Request", "This is not a valid connection request.")
    };
    let _ = stream.set_write_timeout(Some(WAIT));
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    code.map(str::to_owned)
}

fn callback_code<'a>(request: &'a str, state: &str) -> Option<&'a str> {
    let mut line = request.lines().next()?.split_ascii_whitespace();
    if line.next()? != "GET" {
        return None;
    }
    let query = line.next()?.strip_prefix("/?")?;
    if !matches!(line.next(), Some("HTTP/1.1" | "HTTP/1.0")) || line.next().is_some() {
        return None;
    }
    let mut got_state = None;
    let mut code = None;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        match key {
            "state" if got_state.is_none() => got_state = Some(value),
            "code" if code.is_none() => code = Some(value),
            _ => return None,
        }
    }
    (got_state == Some(state)).then_some(())?;
    code.filter(|code| !code.is_empty())
}

fn exchange(
    base: &str,
    code: &str,
    verifier: &str,
    computer: Option<&str>,
    timeout: Duration,
) -> Result<Device, Failure> {
    let computer = computer.map(|name| name.trim().chars().take(NAME_LENGTH).collect::<String>());
    let body = serde_json::json!({ "code": code, "codeVerifier": verifier, "device": computer });
    let body = body.to_string();
    let response = service::agent(timeout)
        .post(format!("{base}{}/token", service::API))
        .header("Content-Type", "application/json")
        .header(service::APP, service::app())
        .send(body.as_bytes())
        .map_err(|_| Failure::Network)?;
    if !response.status().is_success() {
        return Err(service::refused(response));
    }
    let device: Device = service::json(response)?;
    device
        .valid()
        .then_some(device)
        .ok_or(Failure::InvalidResponse)
}
