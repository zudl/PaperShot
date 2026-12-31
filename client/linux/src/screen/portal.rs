//! The desktop portal. Blocks: not on the main thread.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gio::prelude::*;
use gio::{
    Cancellable, DBusCallFlags, DBusMessage, DBusSendMessageFlags, DBusSignalFlags, UnixFDList,
};
use glib::variant::{Handle, ObjectPath};
use glib::{ControlFlow, MainContext, Priority, Variant, VariantDict};
use papershot_core::geometry::{PixelRect, PixelSize};

use super::Frame;
use super::x11::{self, Output};
use crate::bus::session as bus;
use crate::canvas;
use crate::host::Display;

const NAME: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
/// For the answer of the user.
const PATIENCE: Duration = Duration::from_secs(300);

/// By the monitors there are: another set is another permission, and the system would ask at every
/// change between two.
static TOKENS: OnceLock<PathBuf> = OnceLock::new();
/// A token opens one session and is replaced by the next.
static ONE: Mutex<()> = Mutex::new(());

/// Streams of monitors, until dropped.
#[derive(Debug)]
pub struct Session {
    path: String,
}

pub struct Granted {
    pub session: Session,
    pub sources: Vec<Source>,
}

pub struct Source {
    pub node: u32,
    pub display: Display,
    /// In points.
    pub width: i32,
}

struct Stream {
    node: u32,
    at: (i32, i32),
    size: (i32, i32),
}

pub fn keep_tokens(data: &Path) {
    let _ = TOKENS.set(data.join("screen.json"));
}

/// All monitors the user allows, and at least `wanted`: else the system asks once more.
pub fn open(outputs: &[Output], wanted: &[&Output], cursor: bool) -> io::Result<Granted> {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let names: Vec<_> = outputs.iter().map(|output| output.name.as_str()).collect();
    let names = names.join(" ");
    let mut tokens = tokens();
    let token = tokens.remove(&names);
    let known = token.is_some();
    let mut granted = ask(outputs, token, cursor)?;
    let all = |sources: &[Source]| {
        let has = |output: &&Output| sources.iter().any(|one| one.display == output.display);
        wanted.iter().all(has)
    };
    if known && !all(&granted.0.sources) {
        granted = ask(outputs, None, cursor)?;
    }
    let (granted, token) = granted;
    if let Some(token) = token {
        tokens.insert(names, token);
    }
    if let Err(error) = save(&tokens) {
        eprintln!("the permission is not kept: {error}");
    }
    if granted.sources.is_empty() {
        return Err(io::Error::other("no monitor is in the streams"));
    }
    Ok(granted)
}

fn ask(
    outputs: &[Output],
    token: Option<String>,
    cursor: bool,
) -> io::Result<(Granted, Option<String>)> {
    let created = request(SCREEN_CAST, "CreateSession", |options| {
        options.insert("session_handle_token", unique());
        (options,).to_variant()
    })?;
    let path = created.lookup::<String>("session_handle").ok().flatten();
    let session = Session {
        path: path.ok_or_else(|| io::Error::other("no session of the portal"))?,
    };
    let handle = ObjectPath::try_from(session.path.clone()).map_err(io::Error::other)?;
    request(SCREEN_CAST, "SelectSources", |options| {
        options.insert("types", 1u32);
        options.insert("multiple", true);
        options.insert("cursor_mode", if cursor { 2u32 } else { 1 });
        options.insert("persist_mode", 2u32);
        if let Some(token) = token {
            options.insert("restore_token", token);
        }
        (&handle, options).to_variant()
    })?;
    let started = request(SCREEN_CAST, "Start", |options| {
        (&handle, "", options).to_variant()
    })?;
    let streams = started
        .lookup_value("streams", None)
        .map(|streams| streams.iter().filter_map(|stream| read(&stream)).collect())
        .unwrap_or_default();
    let token = started.lookup::<String>("restore_token").ok().flatten();
    let sources = place(streams, outputs);
    Ok((Granted { session, sources }, token))
}

fn read(stream: &Variant) -> Option<Stream> {
    let about = VariantDict::new(Some(&stream.child_value(1)));
    Some(Stream {
        node: stream.child_value(0).get()?,
        at: about.lookup("position").ok()??,
        size: about.lookup("size").ok()??,
    })
}

/// The portal gives places in points of the compositor; XWayland has them times one number, which
/// nobody tells.
fn place(streams: Vec<Stream>, outputs: &[Output]) -> Vec<Source> {
    let Some(first) = streams.first() else {
        return Vec::new();
    };
    let find = |stream: &Stream, times: f64| {
        let near = |own: i32, there: i64| (f64::from(own) * times - there as f64).abs() <= 2.0;
        outputs.iter().find(|output| {
            let PixelRect {
                x,
                y,
                width,
                height,
            } = output.bounds;
            near(stream.at.0, x.into())
                && near(stream.at.1, y.into())
                && near(stream.size.0, width.into())
                && near(stream.size.1, height.into())
        })
    };
    let times = outputs
        .iter()
        .map(|output| f64::from(output.bounds.width) / f64::from(first.size.0.max(1)))
        .max_by_key(|&times| {
            let found = |stream: &&Stream| find(stream, times).is_some();
            streams.iter().filter(found).count()
        })
        .unwrap_or(1.0);
    let source = |stream: &Stream| {
        Some(Source {
            node: stream.node,
            display: find(stream, times)?.display,
            width: stream.size.0,
        })
    };
    streams.iter().filter_map(source).collect()
}

/// One picture of all monitors, in a file.
pub fn screenshot(outputs: &[Output], wanted: &[&Output]) -> io::Result<Vec<Frame>> {
    let taken = request(
        "org.freedesktop.portal.Screenshot",
        "Screenshot",
        |options| {
            options.insert("interactive", false);
            ("", options).to_variant()
        },
    )?;
    let uri = taken.lookup::<String>("uri").ok().flatten();
    let file = uri.and_then(|uri| gio::File::for_uri(&uri).path());
    let file = file.ok_or_else(|| io::Error::other("no picture of the portal"))?;
    let bytes = fs::read(&file);
    // The portal leaves it among the pictures of the user.
    let _ = fs::remove_file(&file);
    let (all, _) = canvas::decode(&bytes?)?;
    let right = |output: &Output| output.bounds.x + output.bounds.width as i32;
    let desktop = outputs.iter().map(right).max().unwrap_or_default();
    let times = f64::from(all.size.width) / f64::from(desktop.max(1));
    let scale = (times * x11::scale()?).max(1.0);
    let along = |at: i32| (f64::from(at) * times).round() as u32;
    let frame = |output: &&Output| {
        let PixelRect {
            x,
            y,
            width,
            height,
        } = output.bounds;
        let (left, top) = (along(x), along(y));
        let size = PixelSize {
            width: along(x + width as i32) - left,
            height: along(y + height as i32) - top,
        };
        let stride = all.size.width as usize * 4;
        let start = top as usize * stride + left as usize * 4;
        let image = super::cast::image(size, all.pixels.get(start..)?, stride, false)?;
        Some(Frame {
            display: output.display,
            image,
            scale,
        })
    };
    let frames: Option<Vec<_>> = wanted.iter().map(frame).collect();
    frames.ok_or_else(|| io::Error::other("the picture of the portal is cut"))
}

impl Session {
    /// For one reader.
    pub fn pipewire(&self) -> io::Result<OwnedFd> {
        let session = ObjectPath::try_from(self.path.clone()).map_err(io::Error::other)?;
        let (answer, files) = bus()?
            .call_with_unix_fd_list_sync(
                Some(NAME),
                PATH,
                SCREEN_CAST,
                "OpenPipeWireRemote",
                Some(&(session, VariantDict::new(None)).to_variant()),
                None,
                DBusCallFlags::NONE,
                // PipeWire inside the portal asks the portal itself for realtime rights. Rarely that
                // is a deadlock until those calls time out: 6 or 25 s in which it answers nobody.
                30000,
                UnixFDList::NONE,
                Cancellable::NONE,
            )
            .map_err(io::Error::other)?;
        let at = answer.child_value(0).get::<Handle>();
        let (Some(Handle(at)), Some(files)) = (at, files) else {
            return Err(io::Error::other("the portal gave no stream"));
        };
        files.get(at).map_err(io::Error::other)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let interface = Some("org.freedesktop.portal.Session");
        let close = DBusMessage::new_method_call(Some(NAME), &self.path, interface, "Close");
        if let Ok(bus) = bus() {
            let _ = bus.send_message(&close, DBusSendMessageFlags::NONE);
        }
    }
}

/// `PermissionDenied`: the user said no.
fn request(
    interface: &str,
    method: &str,
    body: impl FnOnce(&VariantDict) -> Variant,
) -> io::Result<VariantDict> {
    let bus = bus()?;
    let token = unique();
    let own = bus.unique_name().unwrap_or_default();
    let own = own.trim_start_matches(':').replace('.', "_");
    let options = VariantDict::new(None);
    options.insert("handle_token", &token);
    let body = body(&options);
    let answer = Rc::new(RefCell::new(None));
    let context = MainContext::new();
    let wait = || {
        let answered = answer.clone();
        let _answers = bus.subscribe_to_signal(
            Some(NAME),
            Some("org.freedesktop.portal.Request"),
            Some("Response"),
            Some(&format!("{PATH}/request/{own}/{token}")),
            None,
            DBusSignalFlags::NONE,
            move |signal| *answered.borrow_mut() = Some(signal.parameters.clone()),
        );
        bus.call_sync(
            Some(NAME),
            PATH,
            interface,
            method,
            Some(&body),
            None,
            DBusCallFlags::NONE,
            10000,
            Cancellable::NONE,
        )
        .map_err(io::Error::other)?;
        let end = Instant::now() + PATIENCE;
        // Wakes the loop below when nobody answers.
        let timer =
            glib::timeout_source_new(PATIENCE, None, Priority::DEFAULT, || ControlFlow::Break);
        timer.attach(Some(&context));
        while answer.borrow().is_none() && Instant::now() < end {
            context.iteration(true);
        }
        timer.destroy();
        answer
            .take()
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    };
    let answer = context
        .with_thread_default(wait)
        .map_err(io::Error::other)??;
    match answer.child_value(0).get::<u32>() {
        Some(0) => Ok(VariantDict::new(Some(&answer.child_value(1)))),
        Some(1) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The system did not allow it.",
        )),
        _ => Err(io::Error::other(format!("{method} of the portal failed"))),
    }
}

fn unique() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    format!("papershot{}", COUNT.fetch_add(1, Ordering::Relaxed))
}

fn tokens() -> BTreeMap<String, String> {
    let file = TOKENS.get().and_then(|path| fs::read(path).ok());
    file.and_then(|file| serde_json::from_slice(&file).ok())
        .unwrap_or_default()
}

fn save(tokens: &BTreeMap<String, String>) -> io::Result<()> {
    let Some(path) = TOKENS.get() else {
        return Ok(());
    };
    let new = path.with_extension("new");
    fs::write(&new, serde_json::to_vec(tokens)?)?;
    fs::rename(new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wrong one shows a screen the user did not choose. KWin gives XWayland the largest scale
    /// as it is, mutter rounds it up.
    #[test]
    fn a_stream_belongs_to_the_monitor_at_its_place_at_any_scale_of_xwayland() {
        let output = |display, x, width, height| Output {
            display,
            name: String::new(),
            bounds: PixelRect {
                x,
                y: 0,
                width,
                height,
            },
        };
        let stream = |node, x, size| Stream {
            node,
            at: (x, 0),
            size,
        };
        for times in [1.0, 1.5, 2.0] {
            let scaled = |points: f64| (points * times) as u32;
            let first = output(1, 0, scaled(1920.0), scaled(1080.0));
            let second = output(2, scaled(1920.0) as i32, scaled(1280.0), scaled(720.0));
            let streams = vec![stream(20, 1920, (1280, 720)), stream(10, 0, (1920, 1080))];
            let found = place(streams, &[first, second]);
            let found: Vec<_> = found.iter().map(|one| (one.node, one.display)).collect();
            assert_eq!(found, [(20, 2), (10, 1)]);
        }
    }
}
