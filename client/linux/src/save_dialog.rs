//! The Save dialog of the portal, which every desktop fills with its own. The portal does not say
//! where the last one was: that is kept here.

use std::cell::Cell;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::rc::Rc;

use glib::prelude::*;
use glib::{MainLoop, VariantDict};
use papershot_core::saved::{Media, Wanted};

use crate::host::WindowId;
use crate::{bus, instance};

/// `None`: canceled. Runs `waits`, a loop of its own, until the answer; ended otherwise: `None`.
pub fn ask(
    owner: Option<WindowId>,
    wanted: &Wanted,
    waits: &MainLoop,
) -> io::Result<Option<PathBuf>> {
    let owner = owner.map_or_else(String::new, |window| format!("x11:{window:x}"));
    let mut folder = first(wanted.media()).into_os_string().into_vec();
    folder.push(0);
    let options = VariantDict::new(None);
    options.insert("modal", true);
    options.insert("current_folder", folder);
    let (method, title) = match wanted {
        Wanted::File(file) => {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            options.insert("current_name", &*name);
            let kind = file.extension().unwrap_or_default().to_string_lossy();
            let filter = (kind.to_uppercase(), vec![(0u32, format!("*.{kind}"))]);
            options.insert("filters", vec![filter]);
            ("SaveFile", "Save As".to_owned())
        }
        Wanted::Folder(count) => {
            options.insert("directory", true);
            ("OpenFile", format!("Choose a folder for {count} captures"))
        }
    };
    let answer = Rc::new(Cell::new(None));
    let (done, answered) = (waits.clone(), answer.clone());
    let request = bus::request(
        ("org.freedesktop.portal.FileChooser", method),
        |token| {
            options.insert("handle_token", token);
            (owner, title, options).to_variant()
        },
        move |results| {
            answered.set(Some(results.and_then(|results| {
                let uris = results.lookup::<Vec<String>>("uris");
                let uris = uris.map_err(io::Error::other)?.unwrap_or_default();
                let uri = uris.first().ok_or(io::ErrorKind::InvalidData)?;
                let (path, _) = glib::filename_from_uri(uri).map_err(io::Error::other)?;
                Ok(path)
            })));
            done.quit();
        },
    );
    // One that failed at once has answered already, and nothing would end the loop.
    let at_once = answer.take();
    let result = at_once.or_else(|| {
        waits.run();
        let answer = answer.take();
        if answer.is_none()
            && let Some(request) = &request
        {
            bus::close(request);
        }
        answer
    });
    match result {
        None => Ok(None),
        Some(Err(error)) if error.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Some(result) => {
            let path = result?;
            let folder = match wanted {
                Wanted::File(_) => path.parent().unwrap_or(&path),
                Wanted::Folder(_) => &path,
            };
            // Without it the next one begins where this one did.
            let _ = fs::write(kept(), folder.as_os_str().as_bytes());
            Ok(Some(path))
        }
    }
}

fn kept() -> PathBuf {
    instance::data().join("save-folder")
}

fn first(media: Media) -> PathBuf {
    let last = fs::read(kept()).ok().map(OsString::from_vec);
    let last = last.map(PathBuf::from).filter(|folder| folder.is_dir());
    let system = || {
        glib::user_special_dir(match media {
            Media::Picture => glib::UserDirectory::Pictures,
            Media::Video => glib::UserDirectory::Videos,
        })
    };
    last.or_else(system).unwrap_or_else(glib::home_dir)
}
