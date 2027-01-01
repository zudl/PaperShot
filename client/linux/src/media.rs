//! Recordings, by the helper `papershot-media`: GStreamer never loads into this process.

pub mod wire;

use std::env;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use glib::{ControlFlow, IOCondition};
use papershot_core::canvas::Image;
use papershot_core::editor::trim::{self, Range, Stop, THUMB, Timeline};
use papershot_core::geometry::{PixelRect, PixelSize, Rect};
use papershot_core::gif;
use papershot_core::recorder::Taken;
use papershot_core::settings::Recording;

use crate::canvas;
use crate::screen::Cast;
use wire::{Answer, Microphone, Order, Request};

struct Helper {
    child: Child,
    answers: BufReader<ChildStdout>,
}

impl Helper {
    fn start(
        request: &Request,
        orders: Option<UnixStream>,
        inherited: Option<&OwnedFd>,
    ) -> io::Result<Self> {
        let mut command = Command::new(env::current_exe()?.with_file_name("papershot-media"));
        command.arg(serde_json::to_string(request).map_err(io::Error::other)?);
        command.stdin(orders.map_or_else(Stdio::null, |orders| OwnedFd::from(orders).into()));
        command.stdout(Stdio::piped());
        if let Some(inherited) = inherited {
            let fd = inherited.as_raw_fd();
            let keep = move || match unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            };
            unsafe { command.pre_exec(keep) };
        }
        let mut child = command.spawn()?;
        let answers = BufReader::new(child.stdout.take().expect("a pipe"));
        Ok(Self { child, answers })
    }

    /// Before the first answer.
    fn answers_within(&self, limit: Duration) -> io::Result<bool> {
        let mut pipe = libc::pollfd {
            fd: self.answers.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        match unsafe { libc::poll(&raw mut pipe, 1, limit.as_millis() as i32) } {
            -1 => match io::Error::last_os_error() {
                error if error.kind() == io::ErrorKind::Interrupted => Ok(false),
                error => Err(error),
            },
            ready => Ok(ready > 0),
        }
    }

    /// `InvalidData` only when the helper says so: the history deletes such a file.
    fn answer(&mut self) -> io::Result<Answer> {
        let mut line = String::new();
        let read = self.answers.read_line(&mut line);
        if read.map_err(io::Error::other)? == 0 {
            return Err(io::Error::other("papershot-media exited unexpectedly."));
        }
        match serde_json::from_str(&line).map_err(io::Error::other)? {
            Answer::Failed { nothing: true, why } => {
                Err(io::Error::new(io::ErrorKind::InvalidData, why))
            }
            Answer::Failed { why, .. } => Err(io::Error::other(why)),
            answer => Ok(answer),
        }
    }

    fn pixels(&mut self, size: PixelSize) -> io::Result<Image> {
        let mut pixels = vec![0; size.width as usize * size.height as usize * 4];
        self.answers.read_exact(&mut pixels)?;
        Ok(Image::new(size, pixels))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // After its last answer nothing is left to do.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ask(request: &Request) -> io::Result<Answer> {
    Helper::start(request, None, None)?.answer()
}

fn unexpected() -> io::Error {
    io::Error::other("papershot-media version does not match.")
}

/// Fails only when the helper has ended.
fn send(mut orders: &UnixStream, order: &Order) {
    if let Ok(mut line) = serde_json::to_vec(order) {
        line.push(b'\n');
        let _ = orders.write_all(&line);
    }
}

/// Of a running recording; clones control the same one. The flag: it is discarded.
#[derive(Clone)]
pub struct Handle(Option<Arc<UnixStream>>, Arc<AtomicBool>);

/// The other end of a `Handle`, for `record`.
pub struct Orders(io::Result<UnixStream>, Arc<AtomicBool>);

pub fn control() -> (Handle, Orders) {
    let discarded = Arc::<AtomicBool>::default();
    let (ours, theirs) = match UnixStream::pair() {
        Ok((ours, theirs)) => (Some(Arc::new(ours)), Ok(theirs)),
        Err(error) => (None, Err(error)),
    };
    (Handle(ours, discarded.clone()), Orders(theirs, discarded))
}

impl Handle {
    fn send(&self, order: &Order) {
        if let Some(orders) = &self.0 {
            send(orders, order);
        }
    }

    pub fn stop(&self) {
        self.send(&Order::Stop);
    }

    /// Between `true` and `false` the picture stands still, and an end is one of the beginning.
    pub fn hold(&self, on: bool) {
        self.send(&Order::Hold(on));
    }

    pub fn discard(&self) {
        self.1.store(true, Ordering::Relaxed);
        self.send(&Order::Discard);
    }
}

/// Writes `file` until the end, on the thread that calls. `area`: in pixels of the frames.
/// `started`: after the first frame. `silent`: there is no system sound, once. `None`: discarded.
pub fn record(
    cast: Cast,
    area: PixelRect,
    settings: &Recording,
    file: &Path,
    orders: Orders,
    started: &dyn Fn(),
    silent: &dyn Fn(),
) -> Result<Option<Taken>, String> {
    // While the system asked: the helper would open the screen and the microphone first.
    if orders.1.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let request = Request::Record {
        pipewire: cast.pipewire.as_raw_fd(),
        node: cast.node,
        area,
        density: cast.scale,
        settings: settings.clone(),
        file: file.into(),
    };
    let helper = orders
        .0
        .and_then(|orders| Helper::start(&request, Some(orders), Some(&cast.pipewire)));
    let mut helper = helper.map_err(|error| error.to_string())?;
    let mut begun = false;
    loop {
        match helper.answer() {
            Ok(Answer::Started) => {
                begun = true;
                started();
            }
            Ok(Answer::Silent) => silent(),
            Ok(Answer::Discarded) => return Ok(None),
            Ok(Answer::Taken { size, why }) => {
                return Ok(Some(Taken {
                    finished: size,
                    why,
                }));
            }
            Ok(_) => return Err(unexpected().to_string()),
            Err(error) if begun => {
                return Ok(Some(Taken {
                    finished: None,
                    why: Some(error.to_string()),
                }));
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// What the user has to install before `settings` can be recorded; `None`: nothing.
pub fn missing(settings: &Recording) -> Option<String> {
    match ask(&Request::Missing(settings.clone())) {
        Ok(Answer::Packages(packages)) if packages.is_empty() => None,
        Ok(Answer::Packages(packages)) => Some(format!("Recording needs {}.", packages.join(", "))),
        Ok(_) => Some(unexpected().to_string()),
        Err(error) => Some(error.to_string()),
    }
}

fn inputs() -> io::Result<Vec<Microphone>> {
    match ask(&Request::Microphones)? {
        Answer::Microphones(found) => Ok(found),
        _ => Err(unexpected()),
    }
}

/// Id and name.
pub fn microphones() -> io::Result<Vec<(String, String)>> {
    let found = inputs()?.into_iter();
    Ok(found.map(|one| (one.id, one.name)).collect())
}

/// Its id. The system can have what the computer plays as its default: then the first one.
pub fn default_microphone() -> Option<String> {
    let found = inputs().ok()?;
    let default = found.iter().find(|one| one.default).or(found.first());
    default.map(|one| one.id.clone())
}

/// What is needed to cut an MP4.
pub struct Movie {
    /// Times of the pictures that need no earlier one.
    keys: Vec<u64>,
    bit_rate: u32,
}

fn is_gif(file: &Path) -> bool {
    file.extension().is_some_and(|kind| kind == "gif")
}

/// Finishes a file cut by a kill. `InvalidData`: nothing of it can be played.
pub fn whole(file: &Path) -> io::Result<PixelSize> {
    if is_gif(file) {
        return gif::whole(file);
    }
    match ask(&Request::Whole(file.into()))? {
        Answer::Whole(size) => Ok(size),
        _ => Err(unexpected()),
    }
}

pub fn index(file: &Path) -> io::Result<(Timeline, Arc<Movie>)> {
    match ask(&Request::Index(file.into()))? {
        Answer::Index {
            times,
            keys,
            bit_rate,
        } => Ok((Timeline::new(times)?, Arc::new(Movie { keys, bit_rate }))),
        _ => Err(unexpected()),
    }
}

/// The first picture, inside `size`, and how long the file is in seconds.
pub fn still(file: &Path, size: PixelSize) -> io::Result<(Image, f64)> {
    let (picture, length) = if is_gif(file) {
        let first = gif::Preview::open(file)?.picture(0)?;
        let length = gif::timeline(file)?.range().end;
        (canvas::shrink(&first, size)?, length)
    } else {
        let (mut pictures, length) = pictures(file, vec![0], size)?;
        (pictures.pop().ok_or_else(unexpected)?, length)
    };
    Ok((picture, length as f64 / trim::SECOND as f64))
}

/// The pictures at `Timeline::thumbs`, inside `trim::THUMB`.
pub fn strip(file: &Path, timeline: &Timeline) -> io::Result<Vec<Image>> {
    if is_gif(file) {
        return gif::strip(file, timeline, None, |image| {
            canvas::shrink(image, THUMB).ok()
        });
    }
    Ok(pictures(file, timeline.thumbs().collect(), THUMB)?.0)
}

fn pictures(file: &Path, at: Vec<u64>, size: PixelSize) -> io::Result<(Vec<Image>, u64)> {
    let count = at.len();
    let request = Request::Pictures {
        file: file.into(),
        at,
        inside: size,
    };
    let mut helper = Helper::start(&request, None, None)?;
    let Answer::Length(length) = helper.answer()? else {
        return Err(unexpected());
    };
    let mut pictures = Vec::with_capacity(count);
    for _ in 0..count {
        let Answer::Picture { size, .. } = helper.answer()? else {
            return Err(unexpected());
        };
        pictures.push(helper.pixels(size)?);
    }
    Ok((pictures, length))
}

/// No picture from before the cut stays in `to`, not even a hidden one.
pub fn trim(from: &Path, to: &Path, range: Range, movie: &Movie, stop: &Stop) -> io::Result<()> {
    let untouched = movie.keys.binary_search(&range.start).is_ok();
    let request = Request::Trim {
        file: from.into(),
        to: to.into(),
        range,
        bit_rate: (!untouched).then_some(movie.bit_rate),
    };
    let mut helper = Helper::start(&request, None, None)?;
    while !helper.answers_within(Duration::from_millis(50))? {
        if stop.is_asked() {
            return Err(io::ErrorKind::Interrupted.into());
        }
    }
    match helper.answer()? {
        Answer::Done => Ok(()),
        _ => Err(unexpected()),
    }
}

/// From the thread that reads to the main one.
#[derive(Default)]
struct Seen {
    /// Only the last one: a slow window skips the others.
    picture: Option<io::Result<Image>>,
    /// Which order plays, since when and from where.
    plays: Option<(u32, Instant, u64)>,
}

/// Plays an MP4: the sound itself, the pictures through `show`.
pub struct Player {
    orders: UnixStream,
    seen: Arc<Mutex<Seen>>,
    /// Number, start and end of what plays.
    playing: Option<(u32, u64, u64)>,
    count: u32,
    _open: Rc<()>,
}

impl Player {
    /// `show`: on the main thread, pictures inside `size`.
    pub fn open(
        file: &Path,
        size: PixelSize,
        show: impl Fn(io::Result<Image>) + 'static,
    ) -> io::Result<Self> {
        let (orders, theirs) = UnixStream::pair()?;
        let request = Request::Play {
            file: file.into(),
            inside: size,
        };
        let helper = Helper::start(&request, Some(theirs), None)?;
        let seen = Arc::<Mutex<Seen>>::default();
        let (mut bell, wake) = UnixStream::pair()?;
        let reading = seen.clone();
        thread::Builder::new()
            .name("player".into())
            .spawn(move || read(helper, &reading, &wake))?;

        let open = Rc::new(());
        let (window, shared) = (Rc::downgrade(&open), seen.clone());
        let fd = bell.as_raw_fd();
        glib_unix::unix_fd_add_local(fd, IOCondition::IN | IOCondition::HUP, move |_, _| {
            let rung = bell.read(&mut [0; 64]).is_ok_and(|count| count > 0);
            if !rung || window.upgrade().is_none() {
                return ControlFlow::Break;
            }
            let picture = shared.lock().unwrap().picture.take();
            if let Some(picture) = picture {
                show(picture);
            }
            ControlFlow::Continue
        });
        Ok(Self {
            orders,
            seen,
            playing: None,
            count: 0,
            _open: open,
        })
    }
}

fn read(mut helper: Helper, seen: &Mutex<Seen>, mut wake: &UnixStream) {
    loop {
        let picture = helper.answer().and_then(|answer| match answer {
            Answer::Picture { size, at, playing } => Ok((helper.pixels(size)?, at, playing)),
            _ => Err(unexpected()),
        });
        let failed = picture.is_err();
        let mut seen = seen.lock().unwrap();
        let picture = picture.map(|(picture, at, playing)| {
            if let Some(number) = playing
                && seen.plays.is_none_or(|(plays, ..)| plays != number)
            {
                seen.plays = Some((number, Instant::now(), at));
            }
            picture
        });
        let waiting = seen.picture.replace(picture).is_some();
        drop(seen);
        if !waiting && wake.write_all(&[0]).is_err() || failed {
            return;
        }
    }
}

impl trim::Media for Player {
    fn seek(&mut self, at: u64) {
        self.playing = None;
        send(&self.orders, &Order::Seek(at));
    }

    fn play(&mut self, range: Range, at: u64) {
        self.count += 1;
        self.playing = Some((self.count, at, range.end));
        send(&self.orders, &Order::Play(range, at, self.count));
    }

    fn pause(&mut self) {
        self.playing = None;
        send(&self.orders, &Order::Pause);
    }

    /// The surface paints the pictures itself, and over them.
    fn cover(&mut self, _: Option<(Rect, f64)>) {}

    fn tick(&mut self) -> Option<u64> {
        let (number, start, end) = self.playing?;
        // Until its first picture it stands at the start.
        let at = match self.seen.lock().unwrap().plays {
            Some((plays, since, from)) if plays == number => {
                from.saturating_add(since.elapsed().as_nanos() as u64)
            }
            _ => start,
        };
        Some(at.min(end))
    }
}
