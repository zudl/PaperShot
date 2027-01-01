#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, SystemTime};

use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::brand::{self, VERSION};
use crate::captures::{Busy, Question, Shell};
use crate::history::{now, write_atomic};
use crate::keymap::Platform;
use crate::title::show_label;
use crate::upload::service;
use crate::upload::ways::{Known, Ways};

const FIRST: Duration = Duration::from_secs(60);
const LAUNCH_GAP_MS: u64 = 5 * 60 * 1000;
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// The clock of a timer stands still while the machine sleeps, so the time of day is looked at.
const LOOK: Duration = Duration::from_secs(60 * 60);
const TEXT_LIMIT: u64 = 64 * 1024;
const FILE_LIMIT: u64 = 200 * 1024 * 1024;
const ATTEMPT_FILE: &str = "update-attempt";
/// Given to the application that a replacement was to replace, and did not.
const NOT_UPDATED: &str = "--not-updated";
pub const REPLACE: &str = "--replace";

const UNREACHABLE: &str = "Could not reach the update server.";
const REFUSED: &str = "The update failed signature verification.";

pub trait System: Send + 'static {
    const NAME: &str;
    const ARCH: &str;
    /// What the user does when it cannot.
    const BY_HAND: &str = "replace the old app with the new copy";
    /// Whether this user can replace it, in one step, with something from `data`.
    fn replaceable(installed: &Path, data: &Path) -> bool;
    /// The program of the new copy, made of `file` in the empty folder `stage`.
    fn unpack(file: &Path, stage: &Path) -> Option<PathBuf>;
    /// What changes with any change of the copy at `at`.
    fn seal(at: &Path) -> Option<String>;
    /// Whether the system takes `program` for the same application as `installed`.
    fn accepts(_program: &Path, _installed: &Path) -> bool {
        true
    }
    fn installed() -> Option<PathBuf>;
    fn version(installed: &Path) -> Option<String>;
    /// Where the exchange does not: beside the copy this process runs from.
    fn keep_old(_installed: &Path) -> io::Result<()> {
        Ok(())
    }
    /// In the folder that holds it.
    fn show(file: &Path) -> io::Result<()>;
    /// Puts the copy this process runs from in the place of `installed`, in one step.
    fn exchange(installed: &Path) -> io::Result<()>;
    fn start(installed: &Path, argument: Option<&str>) -> io::Result<()>;
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Manifest {
    edition: String,
    system: String,
    arch: String,
    version: String,
    file: String,
    size: u64,
    sha256: String,
}

struct Build<'a> {
    key: &'a str,
    edition: &'a str,
    system: &'a str,
    arch: &'a str,
    version: &'a str,
}

#[derive(Clone)]
pub struct Ready {
    pub version: String,
    pub file: PathBuf,
    sha256: String,
    /// `None`: only the user can put it in place.
    program: Option<Program>,
}

/// Of the new copy, as it was when it was checked.
#[derive(Clone)]
pub struct Program {
    at: PathBuf,
    seal: String,
}

pub type Found = Result<Option<Ready>, &'static str>;

pub enum News {
    Looking,
    /// Per cent of the new version.
    Loading(u8),
    Found(Found),
    /// Not reached, and nobody had asked.
    Nothing,
}

#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    Looking,
    Loading(u8),
    Failed(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Check,
    Restart,
    Show,
}

/// The row of Settings: where it stands, and what the button does next.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Step {
    pub title: String,
    pub line: String,
    pub button: &'static str,
    /// `None`: it is being done, or something else first.
    pub act: Option<Act>,
    /// A new version is there.
    pub ready: bool,
}

/// On the main thread.
#[derive(Default)]
pub struct Updates {
    ready: RefCell<Option<Ready>>,
    stage: RefCell<Stage>,
    /// When there was nothing newer.
    checked: Cell<Option<u64>>,
    on: Arc<AtomicBool>,
    ask: RefCell<Option<Sender<()>>>,
}

impl Updates {
    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    /// `heard` is called on the main thread.
    pub fn watch<S: System>(
        &self,
        data: &Path,
        shell: impl Shell + Send,
        ways: &Arc<Ways>,
        heard: impl Fn(News) + Copy + Send + 'static,
    ) {
        let Some((address, key)) = brand::UPDATES else {
            return;
        };
        let failed = std::env::args().any(|argument| argument == NOT_UPDATED);
        let (ask, asked) = channel();
        if failed {
            let (system, ask) = (shell.clone(), ask.clone());
            shell
                .post(move || system.present(move |captures| offer_by_hand(&captures.shell, &ask)));
        }
        self.ask.replace(Some(ask));
        let (on, folder, ways) = (self.on.clone(), data.join("update"), ways.clone());
        thread::spawn(move || {
            let build = Build {
                key,
                edition: brand::EDITION,
                system: S::NAME,
                arch: S::ARCH,
                version: VERSION,
            };
            let agent = service::agent(Duration::from_secs(300));
            let tell = |news| shell.post(move || heard(news));
            let get = |feed: &str, file: &str, limit| {
                // GitHub answers with the address of the file.
                let ask = agent.get(format!("{feed}/{file}")).config();
                let ask = ask.https_only(true).max_redirects(5).user_agent("updates");
                let ask = ask.timeout_connect(Some(Duration::from_secs(20)));
                let mut answer = ask.http_status_as_error(true).build().call().ok()?;
                let body = answer.body_mut().with_config().limit(limit).reader();
                let told = |part| tell(News::Loading(part));
                match limit > TEXT_LIMIT {
                    true => read(body, limit, told).ok(),
                    false => read(body, limit, |_| {}).ok(),
                }
            };
            let look = || {
                let feeds = feeds(address, &ways.known());
                let found = first(&feeds, |feed| {
                    find(&build, &|file, limit| get(feed, file, limit))
                });
                let Some((manifest, bytes)) = found? else {
                    return Ok(None);
                };
                let kept = keep::<S>(&folder, manifest, &bytes, failed).map(Some);
                kept.map_err(|_| "Could not save the update: the disk may be full.")
            };
            watch(&asked, [FIRST, LOOK], &on, &folder, look, tell);
        });
    }

    pub fn check(&self) {
        let asked = self.ask.borrow().as_ref().map(|ask| ask.send(()));
        if asked == Some(Ok(())) {
            self.stage.replace(Stage::Looking);
        }
    }

    pub fn heard(&self, news: News) {
        self.stage.replace(match news {
            News::Looking => Stage::Looking,
            News::Loading(part) => Stage::Loading(part),
            News::Found(Err(why)) => Stage::Failed(why),
            News::Found(Ok(Some(ready))) => {
                self.ready.replace(Some(ready));
                Stage::Idle
            }
            News::Found(Ok(None)) => {
                self.checked.set(Some(now()));
                Stage::Idle
            }
            News::Nothing => Stage::Idle,
        });
    }

    /// `moment`: day and time as people read them.
    pub fn step(
        &self,
        platform: Platform,
        busy: Option<Busy>,
        moment: impl Fn(u64) -> (String, String),
    ) -> Step {
        let name = brand::NAME;
        if let Some(Ready {
            version, program, ..
        }) = &*self.ready.borrow()
        {
            let title = format!("{name} {version} is ready");
            let (button, act, line) = match (program, busy) {
                (None, _) => (
                    show_label(platform),
                    Some(Act::Show),
                    match platform {
                        Platform::Linux => format!("Quit {name}, then install the package."),
                        _ => format!("Quit {name}, then replace the old app with the new copy."),
                    },
                ),
                (_, Some(busy)) => ("Restart to Update", None, busy.sentence().into()),
                (_, None) => (
                    "Restart to Update",
                    Some(Act::Restart),
                    "Captures, settings, and sign-in are kept.".into(),
                ),
            };
            return Step {
                title,
                line,
                button,
                act,
                ready: true,
            };
        }
        let (button, act, line) = match &*self.stage.borrow() {
            Stage::Idle => {
                let line = self.checked.get().map(|at| {
                    let (day, time) = moment(at);
                    let day = if day == moment(now()).0 {
                        "today"
                    } else {
                        &day
                    };
                    format!("Up to date ({VERSION}) · Checked {day}, {time}")
                });
                ("Check for Updates", Some(Act::Check), line)
            }
            Stage::Looking => ("Check for Updates", None, Some("Checking…".into())),
            Stage::Loading(part) => {
                let line = format!("Downloading update: {part}%");
                ("Check for Updates", None, Some(line))
            }
            Stage::Failed(why) => ("Try Again", Some(Act::Check), Some((*why).into())),
        };
        Step {
            title: "Updates".into(),
            line: line.unwrap_or_default(),
            button,
            act,
            ready: false,
        }
    }

    pub fn ready(&self) -> Option<Ready> {
        self.ready.borrow().clone()
    }

    pub fn line(&self, busy: Option<Busy>) -> Option<(String, bool)> {
        let ready = self.ready.borrow();
        let Ready {
            version, program, ..
        } = ready.as_ref()?;
        Some(match busy {
            _ if program.is_none() => (format!("Update Ready ({version})…"), true),
            Some(why) => (format!("{} ({version})", why.title()), false),
            None => (format!("Restart to Update ({version})"), true),
        })
    }
}

impl Ready {
    pub fn replaces(&self) -> bool {
        self.program.is_some()
    }

    pub fn offer<S: System>(&self, shell: &impl Shell) {
        let wanted = shell.ask(&Question {
            title: format!("{} {} is ready.", brand::NAME, self.version),
            details: format!("Quit, then {}.", S::BY_HAND),
            act: "Show File",
            more: None,
            leave: "Not Now",
            careful: false,
        });
        if wanted {
            self.show::<S>(shell);
        }
    }

    pub fn show<S: System>(&self, shell: &impl Shell) {
        let shown = match is_file(&self.file, &self.sha256) {
            true => S::show(&self.file).map_err(|error| error.to_string()),
            false => Err(REFUSED.into()),
        };
        if let Err(why) = shown {
            shell.fail("Could not show the update.", why);
        }
    }

    /// At the very end of this process: the new copy waits for it.
    pub fn restart<S: System>(&self) -> io::Result<()> {
        let program = self.program.as_ref().ok_or(io::ErrorKind::NotFound)?;
        program.start::<S>()
    }
}

impl Program {
    /// `None`: only the user can put it in place. `folder`: of this process alone.
    pub fn unpack<S: System>(file: &Path, folder: &Path, version: &str) -> Option<Self> {
        let installed = S::installed()?;
        let stage = folder.join("new");
        if !S::replaceable(&installed, folder) || private(&stage).is_err() {
            return None;
        }
        let at = S::unpack(file, &stage)?;
        let fits = S::version(&at)? == version && S::accepts(&at, &installed);
        let seal = S::seal(&at).filter(|_| fits)?;
        Some(Self { at, seal })
    }

    pub fn start<S: System>(&self) -> io::Result<()> {
        let installed = S::installed().ok_or(io::ErrorKind::NotFound)?;
        let old = S::seal(&installed).ok_or(io::ErrorKind::NotFound)?;
        if S::seal(&self.at).as_ref() != Some(&self.seal) {
            return Err(io::Error::other(REFUSED));
        }
        let mut command = Command::new(&self.at);
        command.arg(REPLACE).arg(installed).args([&self.seal, &old]);
        let mut child = command.stdin(Stdio::piped()).spawn()?;
        // The system closes it when this process has ended.
        std::mem::forget(child.stdin.take());
        Ok(())
    }
}

pub fn replace<S: System>() -> io::Result<()> {
    let mut arguments = std::env::args_os().skip(2);
    let mut next = || arguments.next().ok_or(io::ErrorKind::InvalidInput);
    let (installed, seal, old) = (PathBuf::from(next()?), next()?, next()?);
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
    let is = |at: &Path, seal: &OsString| S::seal(at).is_some_and(|there| *seal == *there);
    let own = std::env::current_exe()?;
    let fits = is(&own, &seal) && S::accepts(&own, &installed) && S::keep_old(&installed).is_ok();
    let there = S::version(&installed).and_then(|version| number(&version));
    // The last look before the exchange: whoever put another copy there meanwhile keeps it.
    if there >= number(VERSION) || !is(&installed, &old) {
        return S::start(&installed, None);
    }
    let replaced = fits && S::exchange(&installed).is_ok();
    S::start(&installed, (!replaced).then_some(NOT_UPDATED))
}

/// The version from before runs again, and does not try the exchange twice.
fn offer_by_hand(shell: &impl Shell, ask: &Sender<()>) {
    let wanted = shell.ask(&Question {
        title: format!("{} was not updated.", brand::NAME),
        details: "Still running the previous version. Download the update and install it manually."
            .into(),
        act: "Download",
        more: None,
        leave: "Close",
        careful: false,
    });
    if wanted {
        let _ = ask.send(());
        shell.show_general();
    }
}

fn watch(
    asked: &Receiver<()>,
    [first, again]: [Duration; 2],
    on: &AtomicBool,
    folder: &Path,
    look: impl Fn() -> Found,
    tell: impl Fn(News),
) {
    let attempt = folder.with_file_name(ATTEMPT_FILE);
    let check = |asked: bool, last: &mut Option<SystemTime>| {
        let _ = write_atomic(&attempt, now().to_string().as_bytes());
        tell(News::Looking);
        let found = look();
        if found.is_ok() {
            *last = Some(SystemTime::now());
        }
        let ready = matches!(found, Ok(Some(_)));
        tell(match found {
            Err(_) if !asked => News::Nothing,
            found => News::Found(found),
        });
        ready
    };
    let mut last: Option<SystemTime> = None;
    if on.load(Ordering::Relaxed) && launch_due(&attempt, now()) && check(false, &mut last) {
        // What the user is about to start must not change any more.
        return;
    }
    let mut wait = first;
    let mut fresh = true;
    loop {
        let asked = match asked.recv_timeout(wait) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if std::mem::take(&mut fresh) {
            let _ = clean(folder);
        }
        wait = again;
        let due = last.is_none_or(|last| last.elapsed().map_or(true, |past| past >= EVERY));
        if !asked && !(due && on.load(Ordering::Relaxed)) {
            continue;
        }
        if check(asked, &mut last) {
            return;
        }
    }
}

fn launch_due(attempt: &Path, at: u64) -> bool {
    fs::read_to_string(attempt)
        .ok()
        .and_then(|text| text.parse().ok())
        .and_then(|last| at.checked_sub(last))
        .is_none_or(|elapsed| elapsed >= LAUNCH_GAP_MS)
}

/// The common feed, then the reserve: the server in the settings, at each of its addresses. The key
/// is the same everywhere, so a server cannot offer anything of its own.
fn feeds(address: &str, known: &Known) -> Vec<String> {
    let mut servers = known.all();
    servers.retain(|server| !server.is_empty());
    servers.sort_by_key(|server| server != known.base());
    let mut feeds = vec![address.to_owned()];
    for server in servers {
        let feed = format!("{server}/updates");
        if !feeds.contains(&feed) {
            feeds.push(feed);
        }
    }
    feeds
}

/// Of the feeds one after the other; none answers: what the first one said.
fn first<T>(
    feeds: &[String],
    find: impl Fn(&str) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let mut why = None;
    for feed in feeds {
        match find(feed) {
            Ok(found) => return Ok(found),
            Err(error) => why = why.or(Some(error)),
        }
    }
    Err(why.unwrap_or(UNREACHABLE))
}

/// `get`: a file of the feed, no longer than the limit.
fn find(
    build: &Build,
    get: &dyn Fn(&str, u64) -> Option<Vec<u8>>,
) -> Result<Option<(Manifest, Vec<u8>)>, &'static str> {
    let name = format!("update-{}.json", build.system);
    let text = get(&name, TEXT_LIMIT).ok_or(UNREACHABLE)?;
    let signature = get(&format!("{name}.minisig"), TEXT_LIMIT).ok_or(UNREACHABLE)?;
    let manifest = signed(build, &text, &signature).ok_or(REFUSED)?;
    let theirs = number(&manifest.version).ok_or(REFUSED)?;
    // A test version ends with -…: the release of the same number is not offered to it.
    let own = build.version.split('-').next().and_then(number);
    if Some(theirs) <= own {
        return Ok(None);
    }
    let bytes = get(&manifest.file, manifest.size).ok_or(UNREACHABLE)?;
    let whole = bytes.len() as u64 == manifest.size && sha256(&bytes) == manifest.sha256;
    whole.then_some(Some((manifest, bytes))).ok_or(REFUSED)
}

/// `told`: each new per cent of `size`.
fn read(mut from: impl Read, size: u64, told: impl Fn(u8)) -> io::Result<Vec<u8>> {
    let (mut all, mut part, mut last) = (Vec::new(), [0; 16 * 1024], None);
    loop {
        let count = from.read(&mut part)?;
        if count == 0 {
            return Ok(all);
        }
        all.extend_from_slice(&part[..count]);
        let now = (all.len() as u64 * 100 / size.max(1)).min(100) as u8;
        if last.replace(now) != Some(now) {
            told(now);
        }
    }
}

fn signed(build: &Build, text: &[u8], signature: &[u8]) -> Option<Manifest> {
    let key = PublicKey::from_base64(build.key).ok()?;
    let signature = Signature::decode(std::str::from_utf8(signature).ok()?).ok()?;
    key.verify(text, &signature, false).ok()?;
    let manifest: Manifest = serde_json::from_slice(text).ok()?;
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let fits = manifest.edition == build.edition
        && manifest.system == build.system
        && manifest.arch == build.arch
        && manifest.size <= FILE_LIMIT
        && manifest.file.chars().all(plain)
        && manifest
            .file
            .starts_with(|c: char| c.is_ascii_alphanumeric());
    fits.then_some(manifest)
}

fn keep<S: System>(
    folder: &Path,
    manifest: Manifest,
    bytes: &[u8],
    offer: bool,
) -> io::Result<Ready> {
    clean(folder)?;
    private(folder)?;
    let file = folder.join(&manifest.file);
    fs::write(&file, bytes)?;
    let program = (!offer).then(|| Program::unpack::<S>(&file, folder, &manifest.version));
    Ok(Ready {
        version: manifest.version,
        file,
        sha256: manifest.sha256,
        program: program.flatten(),
    })
}

fn private(folder: &Path) -> io::Result<()> {
    #[allow(unused_mut)]
    let mut new = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
    new.create(folder)
}

/// Fails on a link in its place: what is behind it is not ours.
fn clean(folder: &Path) -> io::Result<()> {
    match fs::symlink_metadata(folder) {
        Ok(there) if there.is_dir() => fs::remove_dir_all(folder),
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn is_file(file: &Path, expected: &str) -> bool {
    fs::read(file).is_ok_and(|bytes| sha256(&bytes) == expected)
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn number(version: &str) -> Option<[u64; 3]> {
    let parts: Vec<_> = version.split('.').map(|part| part.parse().ok()).collect();
    <[Option<u64>; 3]>::try_from(parts)
        .ok()
        .and_then(|[a, b, c]| Some([a?, b?, c?]))
}
