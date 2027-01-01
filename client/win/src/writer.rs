use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread;

use papershot_core::canvas::{Canvas, Image};
use papershot_core::editor::trim::{Range, Stop};
use papershot_core::geometry::PixelSize;
use papershot_core::history::writer::{self, Change, Shell, Writer};
use papershot_core::history::{Hold, Item};
use papershot_core::library::Thumbnail;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::App;
use crate::exchange::{self, Claim};
use crate::recorder::file;
use crate::{canvas, host, library, trim};

pub(crate) const TASK_MESSAGE: u32 = WM_APP + 2;

pub(crate) type Task = Box<dyn FnOnce(&App) + Send>;
pub(crate) type Order = writer::Order<System>;

#[derive(Clone)]
pub(crate) struct System {
    tray: isize,
    tasks: Sender<Task>,
}

impl System {
    pub fn new(tray: HWND, tasks: Sender<Task>) -> Self {
        let tray = tray.0 as isize;
        Self { tray, tasks }
    }

    pub fn window(&self) -> HWND {
        HWND(self.tray as _)
    }

    fn send(&self, task: Task) {
        if self.tasks.send(task).is_ok() {
            let _ =
                unsafe { PostMessageW(Some(self.window()), TASK_MESSAGE, WPARAM(0), LPARAM(0)) };
        }
    }
}

impl Shell for System {
    type Claim = Claim;
    type Movie = Arc<file::Movie>;

    /// The PNGs of `encode` do not carry the scale.
    fn decode(&self, file: &[u8]) -> io::Result<(Image, f64)> {
        let image = canvas::decode(file).map_err(io::Error::other)?;
        Ok((image, 1.0))
    }

    fn thumbnail(file: &Path, size: PixelSize) -> Thumbnail {
        library::thumbnail(file, size)
    }

    fn encode(&self, image: &Image, _: f64) -> Option<Vec<u8>> {
        canvas::png(image).ok()
    }

    fn jpeg(image: &Image) -> Option<Vec<u8>> {
        canvas::jpeg(image).ok()
    }

    fn render(&self, size: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Option<Image> {
        canvas::Drawing::new().ok()?.render(size, paint).ok()
    }

    fn copy(
        &self,
        claim: Claim,
        image: &Image,
        _: f64,
        png: Arc<Vec<u8>>,
        change: Change,
    ) -> Option<()> {
        match copy(claim, image, &png) {
            Ok(Some(sequence)) => {
                let _ = change.set(sequence as isize);
            }
            Ok(None) => {}
            Err(error) => {
                self.send(Box::new(move |app| {
                    app.captures.copy_refused(error.message())
                }));
            }
        }
        Some(())
    }

    fn recover(&self, recording: &Path) -> io::Result<PixelSize> {
        file::whole(recording)
    }

    fn open_recording(&self, item: Item, hold: Hold) -> io::Result<trim::Opened> {
        trim::Opened::read(item, hold, file::index)
    }

    fn cut(
        recording: &trim::Opened,
        movie: &Arc<file::Movie>,
        to: &Path,
        range: Range,
        stop: &Stop,
    ) -> io::Result<()> {
        let timeline = &recording.timeline;
        let pictures = timeline.frame_at(range.end - 1) + 1 - timeline.frame_at(range.start);
        file::trim(&recording.item.file, to, range, movie, pictures, stop)
    }

    fn activity() {
        crate::app::activity();
    }

    fn local_time(&self) -> String {
        let time = unsafe { GetLocalTime() };
        format!(
            "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
            time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond,
        )
    }

    fn trash(path: &Path) -> io::Result<()> {
        library::trash(path)
    }

    fn post(&self, act: impl FnOnce() + Send + 'static) {
        self.send(Box::new(|_| act()));
    }

    fn fail(&self, what: &'static str, why: String) {
        self.send(Box::new(move |app| app.tell(what, why)));
    }
}

pub(crate) fn start(system: System, root: PathBuf, retention_days: u16) -> Sender<Order> {
    let (sender, orders) = channel();
    thread::spawn(move || {
        let _thread = match host::UiThread::new() {
            Ok(thread) => thread,
            Err(error) => {
                return system.fail("Could not load the Library.", error.message());
            }
        };
        let mut writer = Writer::open(system, root, retention_days);
        for order in orders {
            writer.run(order);
        }
    });
    sender
}

fn copy(claim: Claim, image: &Image, png: &[u8]) -> windows::core::Result<Option<u32>> {
    unsafe {
        let window = exchange::owner()?;
        let result = claim.image(window, image, png);
        let _ = DestroyWindow(window);
        result
    }
}
