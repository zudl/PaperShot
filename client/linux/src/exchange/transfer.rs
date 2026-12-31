//! Files for programs in a sandbox, by the FileTransfer portal. A snap may not open what lies in a
//! hidden folder, as our history does, and a Flatpak nothing of ours: the portal lends it the files.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;

use gio::prelude::*;
use gio::{Cancellable, DBusCallFlags, UnixFDList};
use glib::variant::Handle;
use glib::{Variant, VariantDict};

use crate::bus;

pub const KIND: &str = "application/vnd.portal.filetransfer";

/// A message carries no more.
const AT_ONCE: usize = 16;

/// The content of `KIND`.
pub fn start(files: &[PathBuf]) -> io::Result<Vec<u8>> {
    let options = HashMap::from([
        ("writable", false.to_variant()),
        ("autostop", true.to_variant()),
    ]);
    let key = call("StartTransfer", &(options,).to_variant(), None)?;
    let key: String = key
        .child_value(0)
        .get()
        .ok_or_else(|| io::Error::other("the portal gave no key"))?;
    for files in files.chunks(AT_ONCE) {
        let list = UnixFDList::new();
        let mut handles = Vec::new();
        for file in files {
            let at = list.append(File::open(file)?).map_err(io::Error::other)?;
            handles.push(Handle(at));
        }
        let body = (key.as_str(), handles, VariantDict::new(None)).to_variant();
        call("AddFiles", &body, Some(&list))?;
    }
    let mut key = key.into_bytes();
    key.push(0);
    Ok(key)
}

fn call(method: &str, body: &Variant, files: Option<&UnixFDList>) -> io::Result<Variant> {
    bus::session()?
        .call_with_unix_fd_list_sync(
            Some("org.freedesktop.portal.Documents"),
            "/org/freedesktop/portal/documents",
            "org.freedesktop.portal.FileTransfer",
            method,
            Some(body),
            None,
            DBusCallFlags::NONE,
            1000,
            files,
            Cancellable::NONE,
        )
        .map(|(answer, _)| answer)
        .map_err(io::Error::other)
}
