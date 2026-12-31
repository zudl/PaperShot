use std::ffi::c_void;
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};

use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsExcludedFromBackupKey};
use papershot_core::keymap::Platform;
use papershot_core::upload::account::Device;
use papershot_core::upload::flow::Shell;
use papershot_core::upload::sign_in::{SignIns, UNREADABLE, UNSAVED};

use crate::app::data;
use crate::capture::writer::System;

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCopyComputerName(store: *const c_void, encoding: *mut u32) -> *mut CFString;
}

impl Shell for System {
    const PLATFORM: Platform = Platform::Mac;

    fn computer() -> Option<String> {
        // Without a store and without asking for the encoding.
        let name = unsafe { SCDynamicStoreCopyComputerName(null(), null_mut()) };
        let name = unsafe { CFRetained::from_raw(NonNull::new(name)?) };
        Some(name.to_string())
    }

    fn load(&self, base: &str) -> Result<Option<Device>, &'static str> {
        sign_ins().load(base).map_err(|_| UNREADABLE)
    }

    fn store(&self, base: &str, device: &Device) -> Result<(), &'static str> {
        sign_ins().store(base, device).map_err(|_| UNSAVED)
    }

    fn delete(&self, base: &str) -> Result<(), &'static str> {
        sign_ins().delete(base).map_err(|_| UNSAVED)
    }

    fn open_browser(&self, url: &str) -> bool {
        NSURL::URLWithString(&NSString::from_str(url))
            .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
    }
}

/// Not in the Keychain: for a build without a Team ID it asks again after every update.
fn sign_ins() -> SignIns {
    SignIns::new(&data(), leave_out_of_backups)
}

fn leave_out_of_backups(file: &Path) {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
    let yes = NSNumber::new_bool(true);
    let _ = unsafe { url.setResourceValue_forKey_error(Some(&yes), NSURLIsExcludedFromBackupKey) };
}
