//! The Save dialog of macOS. It remembers its last folder itself, one for all kinds.

use std::path::PathBuf;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSModalResponseOK, NSOpenPanel, NSSavePanel};
use objc2_foundation::{
    NSArray, NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSURL,
    NSUserDefaults, ns_string,
};
use papershot_core::saved::{Media, Wanted};

/// `None`: canceled. Runs until then.
pub fn ask(mtm: MainThreadMarker, wanted: &Wanted) -> Option<PathBuf> {
    let panel = match wanted {
        Wanted::File(file) => {
            let panel = NSSavePanel::savePanel(mtm);
            let text = |part: Option<&std::ffi::OsStr>| {
                NSString::from_str(&part.unwrap_or_default().to_string_lossy())
            };
            panel.setNameFieldStringValue(&text(file.file_name()));
            let kinds = NSArray::from_retained_slice(&[text(file.extension())]);
            #[expect(deprecated, reason = "types would need another framework")]
            panel.setAllowedFileTypes(Some(&kinds));
            panel.setExtensionHidden(false);
            panel
        }
        Wanted::Folder(count) => {
            let panel = NSOpenPanel::openPanel(mtm);
            panel.setCanChooseDirectories(true);
            panel.setCanChooseFiles(false);
            panel.setPrompt(Some(ns_string!("Save")));
            let message = format!("Choose a folder for {count} captures.");
            panel.setMessage(Some(&NSString::from_str(&message)));
            Retained::into_super(panel)
        }
    };
    panel.setCanCreateDirectories(true);
    // Else a quit from outside, a logout too, does nothing until the answer.
    panel.setPreventsApplicationTerminationWhenModal(false);
    if !remembers() {
        panel.setDirectoryURL(first(wanted.media()).as_deref());
    }
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    Some(panel.URL()?.path()?.to_string().into())
}

/// Written by the panels of the system after their first answer.
fn remembers() -> bool {
    let kept = [
        ns_string!("NSOSPLastRootDirectory"),
        ns_string!("NSNavLastRootDirectory"),
    ];
    let defaults = NSUserDefaults::standardUserDefaults();
    kept.iter().any(|key| defaults.objectForKey(key).is_some())
}

fn first(media: Media) -> Option<Retained<NSURL>> {
    let folder = match media {
        Media::Picture => NSSearchPathDirectory::PicturesDirectory,
        Media::Video => NSSearchPathDirectory::MoviesDirectory,
    };
    NSFileManager::defaultManager()
        .URLsForDirectory_inDomains(folder, NSSearchPathDomainMask::UserDomainMask)
        .firstObject()
}
