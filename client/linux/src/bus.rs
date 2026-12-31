//! The session bus and the requests of the portals. On the main thread.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use gio::{
    BusType, Cancellable, DBusCallFlags, DBusConnection, DBusSignalFlags, SignalSubscription,
};
use glib::Variant;
use glib::VariantDict;
use glib::variant::ToVariant;
use papershot_core::brand::EDITION;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
/// Of what does not wait for the user.
const SOON: i32 = 2000;

/// One until the end: GIO closes a connection that nobody holds, and the portals know the program
/// by the connection that called `register`.
pub fn session() -> io::Result<DBusConnection> {
    static SESSION: OnceLock<DBusConnection> = OnceLock::new();
    if let Some(session) = SESSION.get() {
        return Ok(session.clone());
    }
    let session = gio::bus_get_sync(BusType::Session, Cancellable::NONE);
    let session = session.map_err(io::Error::other)?;
    Ok(SESSION.get_or_init(|| session).clone())
}

pub fn call(name: &str, path: &str, method: (&str, &str), body: &Variant) -> io::Result<Variant> {
    let (interface, method) = method;
    let (flags, none) = (DBusCallFlags::NONE, Cancellable::NONE);
    session()?
        .call_sync(
            Some(name),
            path,
            interface,
            method,
            Some(body),
            None,
            flags,
            SOON,
            none,
        )
        .map_err(io::Error::other)
}

/// The portals know a program that is not in a sandbox only by this, and only before any other
/// call. Without the installed `.desktop` file they refuse it.
pub fn register() {
    let options = VariantDict::new(None).to_variant();
    let body = Variant::tuple_from_iter([EDITION.to_variant(), options]);
    let method = ("org.freedesktop.host.portal.Registry", "Register");
    if let Err(error) = call(PORTAL, PORTAL_PATH, method, &body) {
        eprintln!("The portals do not know {EDITION}: {error}");
    }
}

thread_local! {
    static COUNT: Cell<u32> = const { Cell::new(0) };
}

/// Different for each call: a part of a path.
pub fn token() -> String {
    let count = COUNT.get() + 1;
    COUNT.set(count);
    format!("shot{}_{count}", std::process::id())
}

/// Takes its dialog away; `request` is what `request` gave.
pub fn close(request: &str) {
    let method = ("org.freedesktop.portal.Request", "Close");
    let _ = call(PORTAL, request, method, &().to_variant());
}

/// Calls a portal; `body` gets the token for its option `handle_token`. `done` once, with the
/// results; `PermissionDenied`: the user has refused.
pub fn request(
    (interface, method): (&str, &str),
    body: impl FnOnce(&str) -> Variant,
    done: impl FnOnce(io::Result<VariantDict>) + 'static,
) -> Option<String> {
    let session = match session() {
        Ok(session) => session,
        Err(error) => {
            done(Err(error));
            return None;
        }
    };
    let token = token();
    let own = session.unique_name().unwrap_or_default();
    let own = own.trim_start_matches(':').replace('.', "_");
    let path = format!("{PORTAL_PATH}/request/{own}/{token}");
    let done = Rc::new(Cell::new(Some(done)));
    let answered: Rc<RefCell<Option<SignalSubscription>>> = Rc::default();
    let (finish, waits) = (done.clone(), answered.clone());
    // Before the call: the answer can be faster than what the call returns.
    let subscription = session.subscribe_to_signal(
        Some(PORTAL),
        Some("org.freedesktop.portal.Request"),
        Some("Response"),
        Some(&path),
        None,
        DBusSignalFlags::NONE,
        move |signal| {
            waits.take();
            let Some(done) = finish.take() else {
                return;
            };
            done(match signal.parameters.get::<(u32, VariantDict)>() {
                Some((0, results)) => Ok(results),
                Some((1, _)) => Err(io::ErrorKind::PermissionDenied.into()),
                _ => Err(io::Error::other("The desktop ended it without an answer.")),
            });
        },
    );
    answered.replace(Some(subscription));
    session.call(
        Some(PORTAL),
        PORTAL_PATH,
        interface,
        method,
        Some(&body(&token)),
        None,
        DBusCallFlags::NONE,
        -1,
        Cancellable::NONE,
        move |called| {
            if let Err(error) = called {
                answered.take();
                if let Some(done) = done.take() {
                    done(Err(io::Error::other(error)));
                }
            }
        },
    );
    Some(path)
}

/// In the file manager, the first one of each folder chosen: that of GNOME opens a window for every
/// file. Blocks while it starts.
pub fn show_files(files: &[PathBuf]) -> io::Result<()> {
    const START: i32 = 20_000;
    let uri = |file: &Path| glib::filename_to_uri(file, None).map_err(io::Error::other);
    let folders: BTreeMap<_, _> = files
        .iter()
        .rev()
        .map(|file| (file.parent(), file))
        .collect();
    let uris: io::Result<Vec<_>> = folders.values().map(|file| uri(file)).collect();
    let uris = uris?;
    let uris: Vec<&str> = uris.iter().map(|uri| uri.as_str()).collect();
    let name = "org.freedesktop.FileManager1";
    let shown = session()?.call_sync(
        Some(name),
        "/org/freedesktop/FileManager1",
        name,
        "ShowItems",
        Some(&(uris, "").to_variant()),
        None,
        DBusCallFlags::NONE,
        START,
        Cancellable::NONE,
    );
    let (Err(_), Some(first)) = (shown, files.first()) else {
        return Ok(());
    };
    let folder = uri(first.parent().unwrap_or(first))?;
    gio::AppInfo::launch_default_for_uri(&folder, gio::AppLaunchContext::NONE)
        .map_err(io::Error::other)
}
