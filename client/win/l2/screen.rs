use std::fs::{self, File};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use papershot_core::brand::FOLDER;
use papershot_core::canvas::Image;
use papershot_win::{canvas, host};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::Credentials::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

use crate::stub;

pub struct Stop {
    pub why: String,
    pub code: i32,
    pub said: String,
}
pub type Done<T> = Result<T, Stop>;

pub fn failure(why: impl std::fmt::Display) -> Stop {
    Stop {
        why: why.to_string(),
        code: 1,
        said: String::new(),
    }
}

fn refused(why: impl std::fmt::Display) -> Stop {
    Stop {
        code: 3,
        ..failure(why)
    }
}

pub fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// Our windows get their messages only here.
pub fn pause(millis: u64) {
    let end = Instant::now() + Duration::from_millis(millis);
    loop {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&message) };
        }
        if Instant::now() >= end {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

pub fn until<T>(what: &str, seconds: f64, mut find: impl FnMut() -> Option<T>) -> Done<T> {
    let start = Instant::now();
    loop {
        if let Some(found) = find() {
            return Ok(found);
        }
        if start.elapsed().as_secs_f64() > seconds {
            return Err(failure(format!("no {what} in {seconds} s")));
        }
        pause(1);
    }
}

#[derive(Clone, Debug)]
pub struct Window {
    pub handle: HWND,
    process: u32,
    pub title: String,
    pub class: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Window {
    fn of(handle: HWND) -> Self {
        let (mut process, mut rect) = (0, RECT::default());
        let (mut title, mut class) = ([0; 256], [0; 256]);
        unsafe {
            GetWindowThreadProcessId(handle, Some(&mut process));
            let _ = GetWindowRect(handle, &mut rect);
        }
        let read = |length: i32, text: &[u16]| String::from_utf16_lossy(&text[..length as usize]);
        let title = unsafe {
            let length = GetWindowTextW(handle, &mut title);
            read(length, &title)
        };
        let class = unsafe {
            let length = GetClassNameW(handle, &mut class);
            read(length, &class)
        };
        Self {
            handle,
            process,
            title,
            class,
            x: rect.left,
            y: rect.top,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
        }
    }

    pub fn is_overlay(&self) -> bool {
        self.class.starts_with("Shot.Surface")
            && self.width >= unsafe { GetSystemMetrics(SM_CXSCREEN) }
    }

    pub fn is_front(&self) -> bool {
        unsafe { GetForegroundWindow() == self.handle }
    }

    pub fn is_owned_by(&self, owner: &Self) -> bool {
        unsafe { GetWindow(self.handle, GW_OWNER) }.is_ok_and(|window| window == owner.handle)
    }

    pub fn cover(&self, (x, y): (i32, i32)) {
        let how = SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = unsafe { SetWindowPos(self.handle, Some(HWND_TOPMOST), x, y, 0, 0, how) };
    }

    pub fn minimise(&self) {
        let command = WPARAM(SC_MINIMIZE as usize);
        let _ = unsafe { PostMessageW(Some(self.handle), WM_SYSCOMMAND, command, LPARAM(0)) };
    }

    pub fn is_restored(&self) -> bool {
        !unsafe { IsIconic(self.handle) }.as_bool()
    }

    /// On the taskbar, by the rule of the system.
    pub fn has_button(&self) -> bool {
        let style = unsafe { GetWindowLongW(self.handle, GWL_EXSTYLE) } as u32;
        let owned = unsafe { GetWindow(self.handle, GW_OWNER) }.is_ok_and(|o| !o.is_invalid());
        !owned && style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 == 0
    }

    pub fn is_open(&self) -> bool {
        unsafe { IsWindow(Some(self.handle)).as_bool() }
    }

    pub fn centre(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    pub fn close(&self) {
        let _ = unsafe { PostMessageW(Some(self.handle), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

fn all_windows() -> Vec<Window> {
    unsafe extern "system" fn visit(window: HWND, list: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(window).as_bool() {
                (*(list.0 as *mut Vec<Window>)).push(Window::of(window));
            }
        }
        true.into()
    }
    let mut list = Vec::new();
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(std::ptr::from_mut(&mut list) as isize)) };
    list
}

pub fn window_at((x, y): (i32, i32)) -> Window {
    Window::of(unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) })
}

pub fn explorer(folder: &Path) -> Done<Window> {
    Command::new("explorer.exe")
        .arg(folder)
        .spawn()
        .map_err(failure)?;
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    let find = || {
        let mut open = all_windows().into_iter();
        open.find(|window| window.class == "CabinetWClass" && window.title.starts_with(&*name))
    };
    let handle = until("Explorer", 20.0, find)?.handle;
    unsafe {
        let _ = SetWindowPos(
            handle,
            Some(HWND_TOPMOST),
            700,
            100,
            700,
            600,
            SWP_NOACTIVATE,
        );
    }
    let window = Window::of(handle);
    let free = || (window_at(window.centre()).handle == handle).then_some(());
    if until("Explorer drop target", 5.0, free).is_err() {
        let over = window_at(window.centre());
        return Err(refused(format!("{over:?} is over the Explorer")));
    }
    Ok(Window::of(handle))
}

fn send(inputs: &[INPUT]) {
    unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
}

fn send_key(key: VIRTUAL_KEY, up: bool) {
    let extended = (VK_PRIOR.0..=VK_DELETE.0).contains(&key.0);
    let mut flags = KEYBD_EVENT_FLAGS::default();
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(key.0.into(), MAPVK_VK_TO_VSC) } as u16;
    send(&[INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }]);
}

fn type_keys(modifiers: &[VIRTUAL_KEY], key: VIRTUAL_KEY) -> Instant {
    for held in modifiers {
        send_key(*held, false);
    }
    let start = Instant::now();
    send_key(key, false);
    send_key(key, true);
    for held in modifiers.iter().rev() {
        send_key(*held, true);
    }
    start
}

fn is_free(modifiers: &[VIRTUAL_KEY], key: u16) -> bool {
    let mut flags = MOD_NOREPEAT;
    for (held, flag) in [
        (VK_CONTROL, MOD_CONTROL),
        (VK_MENU, MOD_ALT),
        (VK_SHIFT, MOD_SHIFT),
    ] {
        if modifiers.contains(&held) {
            flags |= flag;
        }
    }
    let free = unsafe { RegisterHotKey(None, 1, flags, key.into()) }.is_ok();
    if free {
        let _ = unsafe { UnregisterHotKey(None, 1) };
    }
    free
}

/// While PaperShot does not run: a shortcut taken later is its own.
fn all_free() -> bool {
    let digits = [VK_5, VK_7, VK_9, VK_0];
    digits
        .iter()
        .all(|key| is_free(&[VK_CONTROL, VK_MENU], key.0))
        && is_free(&[VK_CONTROL, VK_MENU, VK_SHIFT], VK_0.0)
}

/// Goes to PaperShot whoever is in front, or nowhere: it must hold the shortcut.
pub fn hotkey(modifiers: &[VIRTUAL_KEY], key: u16) -> Done<Instant> {
    if is_free(modifiers, key) {
        return Err(refused(format!("nobody holds the shortcut with {key:#x}")));
    }
    Ok(type_keys(modifiers, VIRTUAL_KEY(key)))
}

pub fn chord(digit: u16) -> Done<Instant> {
    hotkey(&[VK_CONTROL, VK_MENU], digit)
}

/// To the window `steps` further in the list of the system.
pub fn alt_tab(steps: usize) {
    send_key(VK_MENU, false);
    for _ in 0..steps {
        send_key(VK_TAB, false);
        send_key(VK_TAB, true);
        pause(200);
    }
    send_key(VK_MENU, true);
}

/// Of the shortcut with Ctrl+Alt, which are let go before it.
pub fn with_held_digit<T>(digit: VIRTUAL_KEY, act: impl FnOnce() -> Done<T>) -> Done<T> {
    if is_free(&[VK_CONTROL, VK_MENU], digit.0) {
        return Err(refused("nobody holds the shortcut"));
    }
    let keys = [VK_CONTROL, VK_MENU, digit];
    keys.iter().for_each(|key| send_key(*key, false));
    let result = act();
    send_key(VK_MENU, true);
    // As the keyboard repeats it: Ctrl and a digit choose a tool.
    send_key(digit, false);
    pause(50);
    send_key(VK_CONTROL, true);
    send_key(digit, true);
    pause(50);
    result
}

fn mouse(flags: MOUSE_EVENT_FLAGS) {
    send(&[INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    }]);
}

fn point_at((x, y): (i32, i32)) {
    let _ = unsafe { SetCursorPos(x, y) };
    // Only an event of the mouse makes the windows look.
    mouse(MOUSEEVENTF_MOVE);
}

static APP: OnceLock<std::sync::Mutex<u32>> = OnceLock::new();

fn is_ours(window: &Window) -> bool {
    let app = *APP.get_or_init(Default::default).lock().unwrap();
    window.process == app || window.process == std::process::id()
}

fn press_at(at: (i32, i32), button: MOUSE_EVENT_FLAGS) -> Done<()> {
    point_at(at);
    pause(60);
    let under = window_at(at);
    if !is_ours(&under) {
        return Err(refused(format!("{:?} is under the pointer", under.title)));
    }
    mouse(button);
    pause(30);
    Ok(())
}

pub fn click(at: (i32, i32)) -> Done<()> {
    press_at(at, MOUSEEVENTF_LEFTDOWN)?;
    mouse(MOUSEEVENTF_LEFTUP);
    Ok(())
}

pub fn click_right(at: (i32, i32)) -> Done<()> {
    press_at(at, MOUSEEVENTF_RIGHTDOWN)?;
    mouse(MOUSEEVENTF_RIGHTUP);
    Ok(())
}

/// At the speed of a hand. `target`: the only foreign window that may get a drop.
pub fn drag(from: (i32, i32), to: (i32, i32), target: Option<&Window>) -> Done<()> {
    press_at(from, MOUSEEVENTF_LEFTDOWN)?;
    for step in 1..=15 {
        let part = |from: i32, to: i32| from + (to - from) * step / 15;
        point_at((part(from.0, to.0), part(from.1, to.1)));
        pause(16);
    }
    if target.is_some() {
        pause(300);
    }
    let under = window_at(to);
    let allowed = target.map_or_else(|| is_ours(&under), |target| target.handle == under.handle);
    if !allowed {
        type_keys(&[], VK_ESCAPE);
        pause(300);
    }
    mouse(MOUSEEVENTF_LEFTUP);
    if allowed {
        Ok(())
    } else {
        Err(refused(format!("{:?} would get the drop", under.title)))
    }
}

pub const PATTERN_AT: (i32, i32) = (100, 100);
const PATTERN_SIZE: (i32, i32) = (500, 300);
pub const COUNTER_AT: (i32, i32) = (100, 440);
const CELL: i32 = 16;
const BITS: i32 = 24;
pub const COUNTER: (i32, i32) = (BITS * CELL, 48);

/// Every pixel holds its own position, as b, g, r.
pub fn pattern(x: i32, y: i32) -> [u8; 3] {
    [((x >> 8) * 16 + (y >> 8)) as u8, y as u8, x as u8]
}

/// Milliseconds since the first call.
pub fn counter() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

/// The time as white and black cells, neighbours differ in one; the last two are always 1 and 0.
fn counter_picture() -> Vec<u8> {
    let time = counter();
    let code = (time ^ time >> 1) & 0x3F_FFFF | 1 << 22;
    let row = (0..COUNTER.0).flat_map(|x| [if code >> (x / CELL) & 1 == 1 { 255 } else { 0 }; 4]);
    let row: Vec<u8> = row.collect();
    row.repeat(COUNTER.1 as usize)
}

/// Of a counter whose corner is at (`x`, `y`) of the picture.
pub fn read_counter(image: &Image, x: i32, y: i32) -> Option<u32> {
    let (width, height) = size(image);
    let row = y + COUNTER.1 / 2;
    let mut code = 0_u32;
    for bit in 0..BITS {
        let column = x + bit * CELL + CELL / 2;
        if column >= width || row >= height {
            return None;
        }
        match image.pixels[((row * width + column) * 4) as usize] {
            170.. => code |= 1 << bit,
            0..=85 => {}
            _ => return None,
        }
    }
    if code >> 22 != 1 {
        return None;
    }
    let mut time = code & 0x3F_FFFF;
    for shift in [16, 8, 4, 2, 1] {
        time ^= time >> shift;
    }
    Some(time)
}

pub fn size(image: &Image) -> (i32, i32) {
    (image.size.width as i32, image.size.height as i32)
}

pub fn picture(bytes: &[u8]) -> Done<Image> {
    canvas::decode(bytes).map_err(failure)
}

fn draw(window: HWND, (width, height): (i32, i32), pixels: &[u8]) {
    let header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let (wide, high) = (width as u32, height as u32);
    let pixels = pixels.as_ptr().cast();
    unsafe {
        let dc = GetDC(Some(window));
        SetDIBitsToDevice(
            dc,
            0,
            0,
            wide,
            high,
            0,
            0,
            0,
            high,
            pixels,
            &header,
            DIB_RGB_COLORS,
        );
        ReleaseDC(Some(window), dc);
    }
}

unsafe extern "system" fn painted(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if message != WM_PAINT {
            return DefWindowProcW(window, message, wparam, lparam);
        }
        let (width, height) = PATTERN_SIZE;
        let rows = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        let pixels: Vec<u8> = rows
            .flat_map(|(x, y)| {
                let [b, g, r] = pattern(x, y);
                [b, g, r, 255]
            })
            .collect();
        let _ = ValidateRect(Some(window), None);
        draw(window, PATTERN_SIZE, &pixels);
        LRESULT(0)
    }
}

fn test_window(class: PCWSTR, paint: WNDPROC, at: (i32, i32), size: (i32, i32)) -> Done<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None).map_err(failure)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: paint,
            hInstance: instance,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: class,
            ..Default::default()
        });
        let style = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let (x, y) = at;
        let window = CreateWindowExW(
            style,
            class,
            class,
            WS_POPUP,
            x,
            y,
            size.0,
            size.1,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(failure)?;
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        Ok(window)
    }
}

pub struct Framed(HWND);

impl Framed {
    pub fn open() -> Done<Self> {
        let (at, size) = ((700, 100), (500, 300));
        let window = test_window(w!("PaperShot.L2.Framed"), Some(plain), at, size)?;
        unsafe {
            SetWindowLongW(
                window,
                GWL_STYLE,
                (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as i32,
            );
            SetWindowLongW(window, GWL_EXSTYLE, WS_EX_TOPMOST.0 as i32);
            let how = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(window, None, 0, 0, 0, 0, how).map_err(failure)?;
        }
        pause(400);
        Ok(Self(window))
    }

    pub fn centre(&self) -> (i32, i32) {
        self.window().centre()
    }

    pub fn window(&self) -> Window {
        Window::of(self.0)
    }
}

impl Drop for Framed {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

unsafe extern "system" fn plain(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// On a thread of its own: it runs on while the checks wait for something.
fn count() {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let Ok(window) = test_window(w!("Shot.L2.Counter"), Some(plain), COUNTER_AT, COUNTER) else {
        return;
    };
    loop {
        draw(window, COUNTER, &counter_picture());
        pause(4);
    }
}

/// Every core at work, until dropped.
pub struct Load;
static WORKING: AtomicBool = AtomicBool::new(false);

impl Load {
    pub fn start() -> Self {
        WORKING.store(true, Ordering::Relaxed);
        for _ in 0..thread::available_parallelism().map_or(8, usize::from) {
            thread::spawn(|| {
                while WORKING.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        Self
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        WORKING.store(false, Ordering::Relaxed);
    }
}

/// Puts back the scale, the pointer and the clipboard.
pub struct Session {
    pub scale: f64,
    old_scale: Option<i32>,
    pointer: POINT,
    clipboard: Vec<(u32, Vec<u8>)>,
    copies: u32,
    pub pattern: HWND,
    _com: host::UiThread,
}

impl Session {
    /// `percent` 0: the scale stays.
    pub fn start(percent: i32) -> Done<Self> {
        host::enable_per_monitor_dpi().map_err(failure)?;
        let com = host::UiThread::new().map_err(failure)?;
        if unsafe { FindWindowW(TRAY, None) }.is_ok() {
            return Err(refused("PaperShot runs already"));
        }
        if !all_free() {
            return Err(refused("another program has a shortcut of PaperShot"));
        }
        let copies = clipboard::count();
        let clipboard = clipboard::all()?;
        let mut pointer = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pointer) };
        let old_scale = if percent == 0 {
            None
        } else {
            scale::set(percent)?
        };
        let fixture = test_window(w!("Shot.L2"), Some(painted), PATTERN_AT, PATTERN_SIZE).and_then(
            |pattern| {
                let dpi = until("fixture DPI", 5.0, || {
                    let dpi = unsafe { GetDpiForWindow(pattern) };
                    (dpi != 0 && (percent == 0 || dpi as i32 * 100 == 96 * percent)).then_some(dpi)
                })?;
                Ok((pattern, dpi))
            },
        );
        let (pattern, dpi) = fixture.inspect_err(|_| {
            if let Some(old) = old_scale {
                let _ = scale::set(old);
            }
        })?;
        counter();
        thread::spawn(count);
        let _ = unsafe { UpdateWindow(pattern) };
        let scale = f64::from(dpi) / 96.0;
        println!("scale {:.0} %", scale * 100.0);
        Ok(Self {
            scale,
            old_scale,
            pointer,
            clipboard,
            copies,
            pattern,
            _com: com,
        })
    }

    pub fn show(&self) {
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = unsafe { SetWindowPos(self.pattern, Some(HWND_TOPMOST), 0, 0, 0, 0, keep) };
        let _ = unsafe { UpdateWindow(self.pattern) };
    }

    pub fn end(self) -> Done<()> {
        mouse(MOUSEEVENTF_LEFTUP);
        for key in [VK_CONTROL, VK_MENU, VK_SHIFT] {
            send_key(key, true);
        }
        let scale = self.old_scale.map_or(Ok(None), scale::set);
        let _ = unsafe { SetCursorPos(self.pointer.x, self.pointer.y) };
        // That of PaperShot has no owner: its window is closed.
        if clipboard::owner().is_some_and(|owner| !is_ours(&owner)) {
            println!("the clipboard has a copy of another program: left there");
        } else if clipboard::count() != self.copies {
            clipboard::put(self.pattern, &self.clipboard)?;
        }
        scale.map(|_| ())
    }
}

/// The scale of the first display. Windows has no documented call for it.
mod scale {
    use super::*;

    const STEPS: [i32; 8] = [100, 125, 150, 175, 200, 225, 250, 300];

    #[repr(C)]
    #[derive(Default)]
    struct Get {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        smallest: i32,
        current: i32,
        largest: i32,
    }

    #[repr(C)]
    struct Set {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        step: i32,
    }

    /// Gives the old one, `None` when it is the same.
    pub fn set(percent: i32) -> Done<Option<i32>> {
        unsafe {
            let (mut paths, mut modes) = (0, 0);
            let active = QDC_ONLY_ACTIVE_PATHS;
            let sizes = GetDisplayConfigBufferSizes(active, &mut paths, &mut modes);
            sizes.ok().map_err(failure)?;
            let mut path = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
            let mut mode = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
            let (to_path, to_mode) = (path.as_mut_ptr(), mode.as_mut_ptr());
            QueryDisplayConfig(active, &mut paths, to_path, &mut modes, to_mode, None)
                .ok()
                .map_err(failure)?;
            let source = path
                .first()
                .ok_or_else(|| failure("no display"))?
                .sourceInfo;
            let header = |kind, size: usize| DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(kind),
                size: size as u32,
                adapterId: source.adapterId,
                id: source.id,
            };
            let mut now = Get {
                header: header(-3, size_of::<Get>()),
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut now.header) != 0 {
                return Err(failure("the scale cannot be read"));
            }
            let old = STEPS[(now.current - now.smallest) as usize];
            let index = STEPS.iter().position(|step| *step == percent);
            let index = index.ok_or_else(|| failure("no such scale"))? as i32;
            let wanted = Set {
                header: header(-4, size_of::<Set>()),
                step: now.smallest + index,
            };
            if old == percent {
                return Ok(None);
            }
            if DisplayConfigSetDeviceInfo(&wanted.header) != 0 {
                return Err(failure("the scale cannot be changed"));
            }
            Ok(Some(old))
        }
    }
}

pub mod clipboard {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    use windows::Win32::System::Ole::*;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    use super::*;

    pub fn count() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    fn opened<T>(act: impl FnOnce() -> Option<T>) -> Option<T> {
        opened_by(None, act)
    }

    fn opened_by<T>(window: Option<HWND>, act: impl FnOnce() -> Option<T>) -> Option<T> {
        for _ in 0..50 {
            if unsafe { OpenClipboard(window) }.is_ok() {
                let result = act();
                let _ = unsafe { CloseClipboard() };
                return result;
            }
            thread::sleep(Duration::from_millis(2));
        }
        None
    }

    fn data(format: u32) -> Option<Vec<u8>> {
        unsafe {
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let start = GlobalLock(memory).cast::<u8>();
            if start.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(start, GlobalSize(memory)).to_vec();
            let _ = GlobalUnlock(memory);
            Some(bytes)
        }
    }

    fn bytes(format: u32) -> Option<Vec<u8>> {
        opened(|| data(format))
    }

    /// Refuses what cannot be put back.
    pub fn all() -> Done<Vec<(u32, Vec<u8>)>> {
        let handles = [CF_BITMAP, CF_PALETTE].map(|format| u32::from(format.0));
        let of_ole = ["DataObject", "Ole Private Data"];
        let all = opened(|| unsafe {
            let (mut all, mut format) = (Vec::new(), 0);
            loop {
                format = EnumClipboardFormats(format);
                if format == 0 {
                    return Some(all);
                }
                let mut name = [0; 64];
                let length = GetClipboardFormatNameW(format, &mut name).max(0) as usize;
                let name = String::from_utf16_lossy(&name[..length]);
                // Windows makes them again out of the bitmap in memory; the others name an object
                // of the program that copied.
                if handles.contains(&format) && has_bitmap() || of_ole.contains(&&*name) {
                    continue;
                }
                // The later one is made by Windows, and moves the picture when it is put back.
                let bitmaps = [CF_DIB, CF_DIBV5].map(|format| u32::from(format.0));
                let same = |(other, _): &(u32, _)| bitmaps.contains(other);
                if bitmaps.contains(&format) && all.iter().any(same) {
                    continue;
                }
                let metafile = [CF_METAFILEPICT, CF_ENHMETAFILE, CF_BITMAP];
                if metafile.iter().any(|kind| u32::from(kind.0) == format) {
                    return None;
                }
                all.push((format, data(format)?));
            }
        });
        all.ok_or_else(|| refused("the clipboard is busy or holds what cannot be put back"))
    }

    pub fn png() -> Option<Vec<u8>> {
        bytes(unsafe { RegisterClipboardFormatW(w!("PNG")) })
    }

    pub fn has_bitmap() -> bool {
        unsafe { IsClipboardFormatAvailable(CF_DIB.0.into()) }.is_ok()
    }

    pub fn text() -> Option<String> {
        let bytes = bytes(CF_UNICODETEXT.0.into())?;
        let units = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&unit| u16::from_le_bytes(unit));
        let units: Vec<_> = units.take_while(|unit| *unit != 0).collect();
        Some(String::from_utf16_lossy(&units))
    }

    pub fn file() -> Option<std::path::PathBuf> {
        opened(|| unsafe {
            let drop = HDROP(GetClipboardData(CF_HDROP.0.into()).ok()?.0);
            let mut path = [0; 1024];
            let length = DragQueryFileW(drop, 0, Some(&mut path)) as usize;
            Some(String::from_utf16_lossy(&path[..length]).into())
        })
    }

    /// `window`: without one Windows takes nothing after the clipboard was emptied.
    pub fn put(window: HWND, all: &[(u32, Vec<u8>)]) -> Done<()> {
        let done = opened_by(Some(window), || unsafe {
            EmptyClipboard().ok()?;
            for (format, bytes) in all {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
                let target = GlobalLock(memory).cast::<u8>();
                target.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
                let _ = GlobalUnlock(memory);
                SetClipboardData(*format, Some(HANDLE(memory.0))).ok()?;
            }
            Some(())
        });
        done.ok_or_else(|| failure("the clipboard could not be written"))
    }

    pub fn owner() -> Option<Window> {
        unsafe { GetClipboardOwner() }.ok().map(Window::of)
    }
}

pub struct App {
    exe: String,
    /// Takes the place of `%LOCALAPPDATA%`.
    home: PathBuf,
    base: String,
    child: Child,
    /// Read so far of what it tells the user.
    read: usize,
}

const TRAY: PCWSTR = w!("Shot.Tray");

impl App {
    pub fn start(exe: &str, home: &Path, base: &str) -> Done<Self> {
        write_settings(home, "mp4", true)?;
        // The sign-in is looked for under the key, before the server is asked for it.
        let known = format!(r#"{{"main":"{base}","key":"{}"}}"#, stub::key());
        fs::write(home.join(FOLDER).join("reserve.json"), known).map_err(failure)?;
        connect()?;
        Ok(Self {
            exe: exe.into(),
            home: home.into(),
            base: base.into(),
            child: launch(exe, home, base)?,
            read: 0,
        })
    }

    pub fn connect(&self) -> Done<()> {
        connect()
    }

    pub fn disconnect(&self) -> Done<()> {
        disconnect()
    }

    pub fn restart(&mut self) -> Done<()> {
        self.end();
        self.launch()
    }

    pub fn configure(&mut self, format: &str, sound: bool) -> Done<()> {
        self.end();
        write_settings(&self.home, format, sound)?;
        self.launch()
    }

    fn launch(&mut self) -> Done<()> {
        self.read = 0;
        self.child = launch(&self.exe, &self.home, &self.base)?;
        Ok(())
    }

    pub fn remove_icon(&self) -> Done<()> {
        let icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: unsafe { FindWindowW(TRAY, None) }.map_err(failure)?,
            ..Default::default()
        };
        let removed = unsafe { Shell_NotifyIconW(NIM_DELETE, &icon) };
        removed.ok().map_err(failure)
    }

    pub fn ended(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    fn end(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn windows(&self) -> Vec<Window> {
        let mut windows = all_windows();
        windows.retain(|window| window.process == self.child.id());
        windows
    }

    /// Only when it has the keyboard.
    pub fn press(&self, modifiers: &[VIRTUAL_KEY], key: VIRTUAL_KEY) -> Done<()> {
        let front = Window::of(unsafe { GetForegroundWindow() });
        if front.process != self.child.id() {
            let title = front.title;
            return Err(refused(format!("{title:?} would get the key {:#x}", key.0)));
        }
        type_keys(modifiers, key);
        pause(20);
        Ok(())
    }

    /// Since the last call.
    pub fn said(&mut self) -> String {
        let all = fs::read_to_string(log(&self.home)).unwrap_or_default();
        let new = all.get(self.read..).unwrap_or_default().to_owned();
        self.read = all.len();
        new
    }

    pub fn why(&self, what: &str) -> Stop {
        let all = fs::read_to_string(log(&self.home)).unwrap_or_default();
        Stop {
            said: all.get(self.read..).unwrap_or_default().to_owned(),
            ..failure(what)
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.end();
        let _ = disconnect();
    }
}

fn log(home: &Path) -> PathBuf {
    home.join("l2.log")
}

fn launch(exe: &str, home: &Path, base: &str) -> Done<Child> {
    until("free shortcuts", 5.0, || all_free().then_some(())).map_err(|stop| refused(stop.why))?;
    let child = Command::new(exe)
        .env("LOCALAPPDATA", home)
        .env("PAPERSHOT_BASE_URL", base)
        .stderr(File::create(log(home)).map_err(failure)?)
        .spawn()
        .map_err(failure)?;
    end_with_us(&child)?;
    *APP.get_or_init(Default::default).lock().unwrap() = child.id();
    until("PaperShot message loop", 10.0, || {
        let window = unsafe { FindWindowW(TRAY, None) }.ok()?;
        let mut result = 0;
        let answered = unsafe {
            SendMessageTimeoutW(
                window,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                50,
                Some(&mut result),
            )
        };
        (answered.0 != 0).then_some(())
    })?;
    Ok(child)
}

/// Also when this process is killed: the app would keep its shortcuts.
fn end_with_us(child: &Child) -> Done<()> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = size_of_val(&limits) as u32;
    let limits = (&raw const limits).cast();
    unsafe {
        // Never closed: it ends with this process.
        let job = CreateJobObjectW(None, None).map_err(failure)?;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, limits, size)
            .and_then(|()| AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())))
            .map_err(failure)
    }
}

fn write_settings(home: &Path, format: &str, sound: bool) -> Done<()> {
    let text = format!(
        r#"{{"checkUpdates":false,"recording":{{"format":"{format}","systemSound":{sound}}}}}"#
    );
    let directory = home.join(FOLDER);
    fs::create_dir_all(&directory).map_err(failure)?;
    fs::write(directory.join("settings.json"), text).map_err(failure)
}

/// The account of the stub, as the app keeps it: no browser opens.
fn connect() -> Done<()> {
    let target = HSTRING::from(format!("{FOLDER}:{}", stub::key()));
    let email = HSTRING::from("l2@example.test");
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_ptr().cast_mut()),
        CredentialBlobSize: stub::DEVICE.len() as u32,
        CredentialBlob: stub::DEVICE.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_SESSION,
        UserName: PWSTR(email.as_ptr().cast_mut()),
        ..Default::default()
    };
    unsafe { CredWriteW(&credential, 0) }.map_err(failure)
}

fn disconnect() -> Done<()> {
    let target = HSTRING::from(format!("{FOLDER}:{}", stub::key()));
    match unsafe { CredDeleteW(&target, CRED_TYPE_GENERIC, None) } {
        Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
        deleted => deleted.map_err(failure),
    }
}
