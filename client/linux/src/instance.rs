//! One process for each folder of captures.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gio::DBusNodeInfo;
use glib::variant::ToVariant;
use papershot_core::brand::{EDITION, FOLDER};
use papershot_core::keymap::{ACTIONS, Action, Scope};

use crate::bus;

/// The folder of the application.
pub fn data() -> PathBuf {
    glib::user_data_dir().join(FOLDER)
}

/// Two that write one history lose captures. `None`: another one has the folder, also after
/// `patience`: one that quits still saves.
pub fn own(folder: &Path, patience: Duration) -> io::Result<Option<File>> {
    fs::create_dir_all(folder)?;
    let file = File::create(folder.join("lock"))?;
    let end = Instant::now() + patience;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if Instant::now() >= end => return Ok(None),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

const CALLS: &str = "shot.Calls";
const PATH: &str = "/";

/// The id of a global action as the first argument: a desktop that keeps the shortcuts of the
/// application from it can bind this command itself.
pub fn asked() -> Option<&'static Action> {
    let id = std::env::args().nth(1)?;
    global(&id)
}

fn global(id: &str) -> Option<&'static Action> {
    let mut all = ACTIONS.iter();
    all.find(|action| action.scope == Scope::Global && action.id == id)
}

/// Asks the running process. `false`: it does not answer.
pub fn pass_on(action: &Action) -> bool {
    let body = (action.id,).to_variant();
    bus::call(EDITION, PATH, (CALLS, "Run"), &body).is_ok()
}

/// Lets later processes ask for actions.
pub fn listen(run: impl Fn(&'static Action) + 'static) -> io::Result<()> {
    let text = format!(
        r#"<node><interface name="{CALLS}"><method name="Run"><arg type="s" direction="in"/></method></interface></node>"#
    );
    let about = DBusNodeInfo::for_xml(&text).map_err(io::Error::other)?;
    let interface = about.lookup_interface(CALLS).expect("in the text above");
    let bus = bus::session()?;
    bus.register_object(PATH, &interface)
        .method_call(move |_, _, _, _, _, body, answer| {
            let action = body.get::<(String,)>().and_then(|(id,)| global(&id));
            answer.return_value(None);
            if let Some(action) = action {
                run(action);
            }
        })
        .build()
        .map_err(io::Error::other)?;
    gio::bus_own_name_on_connection(
        &bus,
        EDITION,
        gio::BusNameOwnerFlags::NONE,
        |_, _| {},
        |_, _| {},
    );
    Ok(())
}
