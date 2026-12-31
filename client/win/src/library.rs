use std::io;
use std::path::Path;
use std::rc::Rc;

use papershot_core::cloud::List;
use papershot_core::geometry::{PixelSize, Size};
use papershot_core::history::{History, now};
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::library::{self, Command, Entry, Library, Thumbnail, duration};
use papershot_core::surface::Window as _;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;
use windows::core::{HSTRING, Result};

use crate::canvas;
use crate::host::{self, Host, Kind};
use crate::recorder::{apartment, file};

pub(crate) fn open(
    monitor: HMONITOR,
    keys: Rc<Keymap>,
    command: impl Fn(Command) + 'static,
    closed: impl Fn() + 'static,
) -> Result<Host<Library>> {
    let scale = host::scale_of(monitor)?;
    let room = host::work_area(monitor)?;
    let room = Size {
        width: f64::from(room.width) / scale,
        height: f64::from(room.height) / scale,
    };
    let host = Host::open(
        Kind::Window {
            title: "Library",
            smallest: Library::SMALLEST,
        },
        host::centred(monitor, Library::fit(room), WS_OVERLAPPEDWINDOW)?,
        Library::new(Platform::Windows, keys),
        move |_, asked| command(asked),
        closed,
    )?;
    host.show();
    Ok(host)
}

pub(crate) fn entries(history: &History, list: &List) -> Vec<Entry> {
    let captured = |ms| {
        let time = local(ms);
        let day = DAYS[usize::from(time.wDayOfWeek)];
        (
            format!("{day}, {}", date(&time)),
            format!("{:02}:{:02}", time.wHour, time.wMinute),
        )
    };
    library::entries(history, list, now(), captured, |ms| moment(ms).0)
}

pub(crate) fn moment(ms: u64) -> (String, String) {
    let time = local(ms);
    let clock = format!("{:02}:{:02}", time.wHour, time.wMinute);
    (month_day(&time), clock)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn date(time: &SYSTEMTIME) -> String {
    format!("{}, {}", month_day(time), time.wYear)
}

fn month_day(time: &SYSTEMTIME) -> String {
    format!("{} {}", MONTHS[usize::from(time.wMonth) - 1], time.wDay)
}

fn local(ms: u64) -> SYSTEMTIME {
    /// From 1601 to 1970.
    const EPOCH_MS: u64 = 11_644_473_600_000;
    let ticks = ms.saturating_add(EPOCH_MS).saturating_mul(10_000);
    let time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut universal = SYSTEMTIME::default();
    // For a time nobody can mean: a file or an answer of the service can hold any number.
    let mut local = SYSTEMTIME {
        wYear: 1601,
        wMonth: 1,
        wDay: 1,
        ..Default::default()
    };
    unsafe {
        let _ = FileTimeToSystemTime(&time, &mut universal)
            .and_then(|()| SystemTimeToTzSpecificLocalTime(None, &universal, &mut local));
    }
    local
}

pub(crate) fn thumbnail(path: &Path, size: PixelSize) -> Thumbnail {
    if apartment().is_err() {
        return Thumbnail::default();
    }
    if path
        .extension()
        .is_some_and(|kind| kind == "png" || kind == "jpg")
    {
        let image = std::fs::read(path).ok();
        return Thumbnail {
            image: image.and_then(|bytes| canvas::decode_inside(&bytes, size).ok()),
            duration: None,
        };
    }
    match file::still(path) {
        Ok((image, seconds)) => Thumbnail {
            image: canvas::shrink(&image, size).ok(),
            duration: duration(seconds),
        },
        Err(_) => Thumbnail::default(),
    }
}

pub(crate) fn publish(temp: &Path, to: &Path) -> io::Result<()> {
    let [temp, to] = [temp, to].map(HSTRING::from);
    // The kinds are known for the codes of Win32, not for an HRESULT.
    unsafe { MoveFileExW(&temp, &to, MOVEFILE_WRITE_THROUGH) }
        .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))
}

/// On any thread.
pub(crate) fn trash(path: &Path) -> io::Result<()> {
    let _thread = host::UiThread::new()?;
    if !path.try_exists()? {
        return Err(io::ErrorKind::NotFound.into());
    }
    let aborted = unsafe {
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        // It asks only before it deletes for good what the Recycle Bin does not take.
        operation.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOF_NOCONFIRMATION
                | FOF_SILENT
                | FOF_NOERRORUI
                | FOF_WANTNUKEWARNING
                | FOFX_ADDUNDORECORD
                | FOFX_RECYCLEONDELETE,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        operation.DeleteItem(&item, None)?;
        operation.PerformOperations()?;
        operation.GetAnyOperationsAborted()?.as_bool()
    };
    if aborted || path.try_exists()? {
        return Err(io::Error::other(
            "Windows did not move it to the Recycle Bin.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_new_file_never_replaces_one() {
        let name = format!("shot-publish-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let [temp, to] = ["temp", "to"].map(|name| root.join(name));
        fs::write(&temp, "ours").unwrap();
        fs::write(&to, "theirs").unwrap();
        let taken = publish(&temp, &to).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"theirs");
        fs::remove_file(&to).unwrap();
        publish(&temp, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"ours");
        assert!(!temp.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
