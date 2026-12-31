//! The addresses of one server, which is its key: links, list and sign-in are bound to that. The main
//! address is the one in the settings; the others are ways to it while that one is blocked. Each proves
//! itself before it gets a token.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

use super::server::{self, Info};
use super::{Failure, service};
use crate::history::{now, write_atomic};

const WAIT: Duration = service::SOON;
/// Where the person waits for just this server.
pub const FIRST: Duration = Duration::from_secs(10);
const HOUR: u64 = 60 * 60 * 1000;
const DAY: u64 = 24 * HOUR;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Known {
    pub main: String,
    /// Of the server; empty: not asked yet.
    pub key: String,
    /// From the server.
    pub listed: Vec<String>,
    /// From the user, kept in the settings.
    #[serde(skip)]
    pub own: Vec<String>,
    /// In use instead of the main one.
    pub via: Option<String>,
    /// When the main one did not answer last, epoch ms.
    pub blocked_at: u64,
    /// When the server was asked for its list, epoch ms.
    pub asked_at: u64,
}

impl Known {
    fn of(main: &str) -> Self {
        Self {
            main: main.into(),
            ..Self::default()
        }
    }

    pub fn all(&self) -> Vec<String> {
        let mut all = vec![self.main.clone()];
        for address in self.listed.iter().chain(&self.own) {
            if !all.contains(address) {
                all.push(address.clone());
            }
        }
        all
    }

    pub fn base(&self) -> &str {
        self.via.as_ref().unwrap_or(&self.main)
    }
}

fn valid(address: &str) -> Option<String> {
    server::address(address).ok()
}

#[derive(Default)]
pub struct Ways {
    /// `None`: not kept.
    file: Option<PathBuf>,
    known: Mutex<Known>,
    /// The main address and the key it has proved since the start.
    proved: Mutex<Option<(String, String)>>,
}

impl Ways {
    /// The file is only a cache of what the server says. `key`, `own`: of the settings.
    pub fn load(file: PathBuf, main: Option<&str>, key: &str, own: Vec<String>) -> Self {
        let kept = fs::read(&file).ok();
        let kept = kept.and_then(|bytes| serde_json::from_slice::<Known>(&bytes).ok());
        let main = main.unwrap_or_default();
        let kept = kept.filter(|known| known.main == main);
        let mut known = kept.unwrap_or_else(|| Known::of(main));
        known.own = own;
        if known.key.is_empty() {
            known.key = key.into();
        }
        for list in [&mut known.listed, &mut known.own] {
            *list = list.iter().filter_map(|address| valid(address)).collect();
        }
        let all = known.all();
        known.via = known.via.take().filter(|via| all.contains(via));
        Self {
            file: Some(file),
            ..Self::from(known)
        }
    }

    /// Beside its file.
    pub(crate) fn folder(&self) -> Option<PathBuf> {
        Some(self.file.as_ref()?.with_file_name("cloud"))
    }

    fn lock(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn known(&self) -> Known {
        self.lock().clone()
    }

    fn change(&self, main: &str, change: impl FnOnce(&mut Known)) -> io::Result<()> {
        let mut known = self.lock();
        let mut next = known.clone();
        change(&mut next);
        // An answer can come after the user went to another server.
        if known.main != main || next == *known {
            return Ok(());
        }
        let saved = self.file.as_ref().map_or(Ok(()), |file| {
            write_atomic(file, &serde_json::to_vec_pretty(&next)?)
        });
        *known = next;
        saved
    }

    /// `key`: what `identify` found there. The same server under another address keeps the others.
    pub fn enter(&self, main: &str, key: &str) {
        let before = self.known();
        if before.main == main && before.key == key {
            return;
        }
        let _ = self.change(&before.main, |known| {
            let mut next = Known::of(main);
            next.key = key.into();
            if !key.is_empty() && known.key == key {
                (next.listed, next.own) = (known.listed.clone(), known.own.clone());
            }
            *known = next;
        });
        if !key.is_empty() {
            self.prove(main, key);
        }
    }

    fn prove(&self, main: &str, key: &str) {
        let mut proved = self.proved.lock().unwrap_or_else(PoisonError::into_inner);
        *proved = Some((main.into(), key.into()));
    }

    fn is_proved(&self, known: &Known) -> bool {
        let proved = self.proved.lock().unwrap_or_else(PoisonError::into_inner);
        let proved = proved.as_ref();
        proved.is_some_and(|(main, key)| *main == known.main && *key == known.key)
    }

    /// Who the server at `base` is, before a sign-in. `base`: what `reach` gave.
    pub fn meet(&self, base: &str) -> Result<String, &'static str> {
        let known = self.known();
        if base != known.main {
            // The person can have gone to another server meanwhile.
            let is_known = !known.key.is_empty() && known.all().iter().any(|one| one == base);
            return is_known.then_some(known.key).ok_or(server::UNREACHABLE);
        }
        let key = identify(base, FIRST)?.key;
        let _ = self.change(base, |known| known.key = key.clone());
        self.prove(base, &key);
        Ok(key)
    }

    pub fn set_own(&self, own: Vec<String>) {
        // Only what is in use goes to the file, and that is asked again.
        let _ = self.change(&self.known().main, |known| {
            known.own = own;
            let all = known.all();
            known.via = known.via.take().filter(|via| all.contains(via));
        });
    }

    pub fn has_reserve(&self) -> bool {
        let known = self.lock();
        !known.key.is_empty() && known.all().len() > 1
    }

    /// The address a token may go to: each has proved that it is of this server, the main one once
    /// since the start. Its name can have lapsed and belong to somebody else.
    ///
    /// `key`: the server the token is of. The addresses here can be those of the next one already.
    pub fn ready(&self, key: &str) -> Result<String, Failure> {
        let known = self.known();
        if known.key != key {
            return Err(Failure::SessionChanged);
        }
        if let Some(via) = known.via.clone() {
            if now().abs_diff(known.blocked_at) >= HOUR && self.goes_back(&known) {
                return Ok(known.main);
            }
            if proves(&via, &known.key) {
                return Ok(via);
            }
            return self.find(key, &[via]).ok_or(Failure::Network);
        }
        if self.is_proved(&known) {
            return Ok(known.main);
        }
        let mut proof = self.look(&known);
        // The network of the user can fail for a moment too: that is no block.
        if matches!(proof, Err(Failure::Network)) && self.has_reserve() {
            thread::sleep(service::PAUSE);
            proof = self.look(&known);
        }
        match proof {
            Ok(()) => Ok(known.main),
            Err(failure) => self.find(key, &[known.main]).ok_or(failure),
        }
    }

    fn look(&self, known: &Known) -> Result<(), Failure> {
        let info = identify(&known.main, WAIT).map_err(|why| match why {
            server::UNREACHABLE => Failure::Network,
            why => Failure::Unfit(why),
        })?;
        if info.key != known.key {
            // Set up anew: it knows nobody.
            return Err(Failure::SignInRequired);
        }
        self.prove(&known.main, &info.key);
        Ok(())
    }

    fn goes_back(&self, known: &Known) -> bool {
        let answers = proves(&known.main, &known.key);
        if answers {
            self.prove(&known.main, &known.key);
        }
        let _ = self.change(&known.main, |next| {
            if answers {
                next.via = None;
            } else {
                next.blocked_at = now();
            }
        });
        answers
    }

    /// The one in use if it answers, else another that does; none does: the main one.
    pub fn reach(&self) -> String {
        let known = self.known();
        let base = known.base().to_owned();
        if !self.has_reserve() || proves(&base, &known.key) {
            return base;
        }
        self.find(&known.key, &[base]).unwrap_or(known.main)
    }

    /// The first address to prove itself, `tried` ones left out; it is in use from now on.
    pub fn find(&self, key: &str, tried: &[String]) -> Option<String> {
        let known = self.known();
        if known.key.is_empty() || known.key != key {
            return None;
        }
        let (proved, found) = mpsc::channel();
        for address in known.all() {
            if tried.contains(&address) {
                continue;
            }
            let (proved, key) = (proved.clone(), known.key.clone());
            thread::spawn(move || {
                if proves(&address, &key) {
                    let _ = proved.send(address);
                }
            });
        }
        drop(proved);
        let address = found.recv().ok()?;
        let _ = self.change(&known.main, |next| {
            next.via = Some(address.clone()).filter(|address| *address != next.main);
            next.blocked_at = now();
        });
        Some(address)
    }

    pub fn is_due(&self) -> bool {
        now().abs_diff(self.lock().asked_at) >= DAY
    }

    /// Goes back to the main address if that answers again, and asks for the list.
    pub fn refresh(&self, key: &str, token: &str) {
        let before = self.known();
        let main = before.main.clone();
        if before.key == key && before.via.is_some() {
            self.goes_back(&before);
        }
        let Ok(base) = self.ready(key) else { return };
        let known = self.known();
        if known.main != main || known.key != key {
            return;
        }
        let nonce = nonce();
        let Ok(answer) = server::ask(&base, &nonce, Some(token), WAIT) else {
            return;
        };
        let list = answer.addresses.as_deref();
        if list.is_some() && !is_signed(&known.key, &nonce, &base, list, &answer.proof) {
            return;
        }
        let _ = self.change(&main, |known| {
            known.asked_at = now();
            if let Some(list) = list {
                known.listed = list.iter().filter_map(|address| valid(address)).collect();
                known.listed.retain(|address| *address != known.main);
                let all = known.all();
                known.via = known.via.take().filter(|via| all.contains(via));
            }
        });
    }
}

impl From<Known> for Ways {
    fn from(known: Known) -> Self {
        Self {
            known: Mutex::new(known),
            ..Self::default()
        }
    }
}

/// The server at `address`, which has to prove that it is one of its own: else anybody could show the
/// key of another server and get the token for that.
pub fn identify(address: &str, wait: Duration) -> Result<Info, &'static str> {
    let nonce = nonce();
    let info = server::ask(address, &nonce, None, wait)?;
    if !is_signed(&info.key, &nonce, address, None, &info.proof) {
        return Err("This server uses a different address. Enter its configured address.");
    }
    Ok(info)
}

fn nonce() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("random numbers of the system");
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

fn proves(address: &str, key: &str) -> bool {
    let nonce = nonce();
    server::ask(address, &nonce, None, WAIT)
        .is_ok_and(|answer| is_signed(key, &nonce, address, None, &answer.proof))
}

/// The text is that of `server/src/key.rs`.
fn is_signed(key: &str, nonce: &str, address: &str, list: Option<&[String]>, proof: &str) -> bool {
    let mut text = format!("papershot-server\n{nonce}\n{address}");
    if let Some(list) = list {
        text += &format!("\n{}", list.join("\n"));
    }
    let (Ok(key), Ok(proof)) = (PublicKey::from_base64(key), Signature::decode(proof)) else {
        return false;
    };
    key.verify(text.as_bytes(), &proof, true).is_ok()
}
