use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::{Duration, Instant};

use papershot_core::canvas::Image;
use papershot_core::surface::Clip;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BI_BITFIELDS, BITMAPV5HEADER, LCS_GM_IMAGES};
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::ColorSystem::LCS_sRGB;
use windows::Win32::UI::Shell::{DROPFILES, SHCreateStdEnumFmtEtc};
use windows::core::{BOOL, Error, HRESULT, Ref, Result, implement, w};

use crate::canvas;

struct Global(HGLOBAL);

impl Global {
    fn new(bytes: &[u8]) -> Result<Self> {
        unsafe {
            let memory = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len())?);
            let target = GlobalLock(memory.0);
            if target.is_null() {
                return Err(Error::from_thread());
            }
            target
                .cast::<u8>()
                .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            let _ = GlobalUnlock(memory.0);
            Ok(memory)
        }
    }

    fn publish(self, format: u32) -> Result<()> {
        unsafe { SetClipboardData(format, Some(HANDLE(self.0.0)))? };
        std::mem::forget(self);
        Ok(())
    }
    fn medium(self) -> STGMEDIUM {
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: self.0 },
            ..Default::default()
        };
        std::mem::forget(self);
        medium
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        let _ = unsafe { GlobalFree(Some(self.0)) };
    }
}

pub fn copy(window: HWND, clip: Clip) -> Result<()> {
    publish(window, formats(clip)?)
}

/// Puts `clip` where `sequence` was; `None`: something newer is there.
pub(crate) fn replace(window: HWND, sequence: u32, clip: Clip) -> Result<Option<u32>> {
    Claim(sequence).publish(window, formats(clip)?)
}

/// Empties the clipboard if it is still at `sequence`, and gives the number after it.
pub(crate) fn clear(window: HWND, sequence: u32) -> Result<Option<u32>> {
    opened(window, || unsafe {
        if GetClipboardSequenceNumber() != sequence {
            return Ok(None);
        }
        EmptyClipboard()?;
        Ok(Some(GetClipboardSequenceNumber()))
    })
}

fn formats(clip: Clip) -> Result<Vec<(u32, Global)>> {
    Ok(match clip {
        Clip::Text(text) => {
            let bytes: Vec<_> = text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            vec![(CF_UNICODETEXT.0.into(), Global::new(&bytes)?)]
        }
        Clip::Files(paths) => vec![(CF_HDROP.0.into(), Global::new(&file_drop(&paths)?)?)],
    })
}

fn image_formats(image: &Image, png: &[u8]) -> Result<Vec<(u32, Global)>> {
    Ok(vec![
        (png_format()?.into(), Global::new(png)?),
        (CF_DIBV5.0.into(), Global::new(&dib(image))?),
    ])
}

pub(crate) struct Claim(pub u32);

impl Claim {
    /// Emptied: until then nothing older can be pasted in its place.
    pub fn new(window: HWND) -> Result<Self> {
        opened(window, || unsafe {
            EmptyClipboard()?;
            Ok(Self(GetClipboardSequenceNumber()))
        })
    }

    /// The clipboard keeps what it has until then.
    pub fn later() -> Self {
        Self(unsafe { GetClipboardSequenceNumber() })
    }

    /// For what is there at `sequence`.
    pub fn at(sequence: u32) -> Self {
        Self(sequence)
    }

    /// `Some`: the sequence number of this write; `None`: something newer is there.
    pub fn image(self, window: HWND, image: &Image, png: &[u8]) -> Result<Option<u32>> {
        self.publish(window, image_formats(image, png)?)
    }

    pub fn files(self, window: HWND, files: &[PathBuf]) -> Result<Option<u32>> {
        let files = Global::new(&file_drop(files)?)?;
        self.publish(window, vec![(CF_HDROP.0.into(), files)])
    }

    fn publish(self, window: HWND, formats: Vec<(u32, Global)>) -> Result<Option<u32>> {
        let written = opened(window, || {
            let current = unsafe { GetClipboardSequenceNumber() } == self.0;
            if current {
                put(formats)?;
            }
            Ok(current)
        })?;
        // Closing it counts too: the system adds the formats it converts to.
        let sequence = unsafe { GetClipboardSequenceNumber() };
        let owned = unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == window);
        Ok((written && owned).then_some(sequence))
    }
}

/// A window only to own the clipboard.
pub(crate) fn owner() -> Result<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::*;

    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            None,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
}

fn publish(window: HWND, formats: Vec<(u32, Global)>) -> Result<()> {
    opened(window, || put(formats))
}

fn opened<T>(window: HWND, act: impl FnOnce() -> Result<T>) -> Result<T> {
    /// Clipboard managers look into it after every change.
    const BUSY: Duration = Duration::from_millis(200);
    let start = Instant::now();
    unsafe {
        while let Err(error) = OpenClipboard(Some(window)) {
            if start.elapsed() > BUSY {
                return Err(error);
            }
            sleep(Duration::from_millis(1));
        }
        let result = act();
        CloseClipboard()?;
        result
    }
}

fn put(formats: Vec<(u32, Global)>) -> Result<()> {
    unsafe { EmptyClipboard()? };
    for (format, memory) in formats {
        memory.publish(format)?;
    }
    Ok(())
}

fn png_format() -> Result<u16> {
    let format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if format == 0 {
        Err(Error::from_thread())
    } else {
        Ok(format as u16)
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|error| Error::new(E_FAIL, error.to_string()))
}

fn file_drop(paths: &[PathBuf]) -> Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(E_INVALIDARG.into());
    }
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    let mut bytes = unsafe {
        std::slice::from_raw_parts(std::ptr::from_ref(&header).cast(), size_of::<DROPFILES>())
    }
    .to_vec();
    for path in paths {
        let path =
            std::path::absolute(path).map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        bytes.extend(
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .flat_map(u16::to_le_bytes),
        );
    }
    bytes.extend_from_slice(&[0, 0]);
    Ok(bytes)
}

fn dib(image: &Image) -> Vec<u8> {
    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: image.size.width as i32,
        bV5Height: -(image.size.height as i32),
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: image.pixels.len() as u32,
        bV5RedMask: 0x00ff0000,
        bV5GreenMask: 0x0000ff00,
        bV5BlueMask: 0x000000ff,
        bV5AlphaMask: 0xff000000,
        bV5CSType: LCS_sRGB.0 as u32,
        bV5Intent: LCS_GM_IMAGES as u32,
        ..Default::default()
    };
    let mut bytes = Vec::with_capacity(size_of::<BITMAPV5HEADER>() + image.pixels.len());
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(&header).cast(),
            size_of::<BITMAPV5HEADER>(),
        )
    });
    for &[b, g, r, a] in image.pixels.as_chunks::<4>().0 {
        let straight = |channel: u8| {
            (u32::from(channel) * 255 + u32::from(a) / 2)
                .checked_div(u32::from(a))
                .unwrap_or_default()
                .min(255) as u8
        };
        bytes.extend_from_slice(&[straight(b), straight(g), straight(r), a]);
    }
    bytes
}

pub fn drag(paths: &[PathBuf]) -> Result<bool> {
    unsafe {
        let data = drag_data(paths)?;
        let source: IDropSource = DragSource.into();
        let mut effect = DROPEFFECT_NONE;
        let result = DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect);
        result.ok()?;
        Ok(result == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE)
    }
}

fn drag_data(paths: &[PathBuf]) -> Result<IDataObject> {
    let image = match paths {
        [path]
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png")) =>
        {
            Some((
                std::path::absolute(path).map_err(|error| Error::new(E_FAIL, error.to_string()))?,
                png_format()?,
            ))
        }
        _ => None,
    };
    Ok(DragData {
        files: file_drop(paths)?,
        image,
    }
    .into())
}

#[implement(IDataObject)]
struct DragData {
    files: Vec<u8>,
    image: Option<(PathBuf, u16)>,
}

fn format(id: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ptd: null_mut(),
    }
}

impl IDataObject_Impl for DragData_Impl {
    fn GetData(&self, request: *const FORMATETC) -> Result<STGMEDIUM> {
        self.QueryGetData(request).ok()?;
        let id = unsafe { (*request).cfFormat };
        if id == CF_HDROP.0 {
            return Ok(Global::new(&self.files)?.medium());
        }
        let (path, png) = self.image.as_ref().ok_or(DV_E_FORMATETC)?;
        let bytes = read(path)?;
        let bytes = if id == *png {
            bytes
        } else {
            dib(&canvas::decode(&bytes)?)
        };
        Ok(Global::new(&bytes)?.medium())
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, request: *const FORMATETC) -> HRESULT {
        let Some(request) = (unsafe { request.as_ref() }) else {
            return E_POINTER;
        };
        if request.dwAspect != DVASPECT_CONTENT.0 {
            return DV_E_DVASPECT;
        }
        if request.lindex != -1 {
            return DV_E_LINDEX;
        }
        if request.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            return DV_E_TYMED;
        }
        if request.cfFormat == CF_HDROP.0
            || self
                .image
                .as_ref()
                .is_some_and(|(_, png)| request.cfFormat == *png || request.cfFormat == CF_DIBV5.0)
        {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, output: *mut FORMATETC) -> HRESULT {
        if output.is_null() {
            return E_POINTER;
        }
        unsafe { std::ptr::addr_of_mut!((*output).ptd).write(null_mut()) };
        DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let mut formats = vec![format(CF_HDROP.0)];
        if let Some((_, png)) = &self.image {
            formats.extend([format(*png), format(CF_DIBV5.0)]);
        }
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource)]
struct DragSource;

impl IDropSource_Impl for DragSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[cfg(test)]
#[test]
fn drag_exposes_paths_before_reading_the_image() {
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    let _thread = crate::host::UiThread::new().unwrap();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("missing-drag-test.png");
    let object = drag_data(&[path]).unwrap();
    unsafe {
        let mut medium = object.GetData(&format(CF_HDROP.0)).unwrap();
        let drop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        ReleaseStgMedium(&mut medium);
        assert_eq!(count, 1);
        assert_eq!(object.QueryGetData(&format(png_format().unwrap())), S_OK);
        assert!(object.GetData(&format(png_format().unwrap())).is_err());
    }
}

/// In a process of its own with its own window station: not the clipboard of the user.
#[cfg(test)]
#[test]
fn an_accepted_copy_removes_the_old_content_and_spares_a_newer_one() {
    use windows::Win32::System::StationsAndDesktops::*;
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

    const CHILD: &str = "PAPERSHOT_CLIPBOARD_TEST";
    if std::env::var_os(CHILD).is_none() {
        let name = "exchange::an_accepted_copy_removes_the_old_content_and_spares_a_newer_one";
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{output}");
        assert!(output.contains("1 passed"), "{output}");
        return;
    }
    const ALL: u32 = 0x1000_0000;
    unsafe {
        let station = CreateWindowStationW(None, 0, ALL, None).unwrap();
        SetProcessWindowStation(station).unwrap();
        let desktop =
            CreateDesktopW(w!("test"), None, None, Default::default(), ALL, None).unwrap();
        SetThreadDesktop(desktop).unwrap();
    }
    let window = owner().unwrap();
    let sequence = || unsafe { GetClipboardSequenceNumber() };
    let put = |text: &str| copy(window, Clip::Text(text.into())).unwrap();
    let has = |format: u32| unsafe { IsClipboardFormatAvailable(format) }.is_ok();
    let (text, png) = (CF_UNICODETEXT.0.into(), png_format().unwrap().into());
    let size = papershot_core::geometry::PixelSize {
        width: 1,
        height: 1,
    };
    let image = Image::new(size, vec![0, 0, 255, 255]);
    let files = [PathBuf::from("a.png")];

    put("unredacted");
    let claim = Claim::new(window).unwrap();
    assert!(!has(text));
    let written = claim.image(window, &image, b"png").unwrap();
    assert!(has(png));
    assert_eq!(written, Some(unsafe { GetClipboardSequenceNumber() }));

    let claim = Claim::new(window).unwrap();
    assert!(!has(png));
    assert!(claim.files(window, &files).unwrap().is_some());
    assert!(has(CF_HDROP.0.into()));

    for of_files in [false, true] {
        let claim = Claim::new(window).unwrap();
        put("newer");
        let written = if of_files {
            claim.files(window, &files)
        } else {
            claim.image(window, &image, b"png")
        };
        assert_eq!(written.unwrap(), None);
        assert!(has(text) && !has(png) && !has(CF_HDROP.0.into()));
    }

    // As the history writer copies: its window is gone before anyone asks for the number.
    let claim = Claim::new(window).unwrap();
    let writer = owner().unwrap();
    let written = claim.image(writer, &image, b"png").unwrap().unwrap();
    unsafe { DestroyWindow(writer).unwrap() };
    assert_eq!(written, sequence());
    let pasted = opened(window, || unsafe { GetClipboardData(CF_DIB.0.into()) });
    assert!(pasted.is_ok());
    assert_eq!(written, sequence(), "a paste");

    let files = Clip::Files(files.into());
    let after = replace(window, written, files.clone()).unwrap().unwrap();
    assert!(has(CF_HDROP.0.into()) && !has(png));
    assert_eq!(after, sequence());
    put("newer");
    assert_eq!(replace(window, after, files).unwrap(), None);
    assert_eq!(clear(window, after).unwrap(), None);
    assert!(has(text));
    let cleared = clear(window, sequence()).unwrap();
    assert_eq!(cleared, Some(sequence()));
    assert!(!has(text));
}
