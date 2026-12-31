mod audio;
mod frame;
mod mp4;

use std::io::{Error, Result};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use papershot_core::geometry::PixelRect;
use papershot_core::gif::Writer;
use papershot_core::recorder::{GIF_LIMIT, Taken};
use papershot_core::settings::{Format, Recording};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::WindowsProgramming::{
    QueryInterruptTimePrecise, QueryUnbiasedInterruptTimePrecise,
};

pub use audio::has_output;
use frame::Frames;
pub(crate) use frame::{Press, Pressed};
use mp4::Mp4;
pub(crate) use mp4::file;

static MTA: OnceLock<windows::core::Result<()>> = OnceLock::new();

/// The projected WGC factory stays cached even when the last apartment closes: this one never does.
pub(crate) fn apartment() -> windows::core::Result<()> {
    MTA.get_or_init(windows::core::init_mta).clone()
}

/// Ends a recording, also one that has not begun yet.
pub(crate) fn control() -> (Handle, Receiver<Command>) {
    let (control, commands) = channel();
    (Handle(control, Held::default()), commands)
}

/// Writes `area` of the desktop to `path` until a command. `None`: there is nothing to keep.
/// `started` is called after the first picture, `silent` when the system sound is missing from then
/// on.
pub(crate) fn record(
    area: PixelRect,
    settings: &Recording,
    path: &Path,
    (commands, held): (&Receiver<Command>, &Held),
    started: &dyn Fn(),
    silent: Rc<dyn Fn()>,
    press: Pressed,
) -> std::result::Result<Option<Taken>, String> {
    let begin = || -> Result<_> {
        apartment().map_err(Error::other)?;
        // The windows of the chosen area have just closed.
        for _ in 0..2 {
            let _ = unsafe { DwmFlush() };
        }
        let mut frames = Frames::new(area, settings, press)?;
        let mut output = Output::start(&mut frames, settings, path, silent)?;
        let start = Instant::now();
        output.start_sound()?;
        Ok((frames, output, start))
    };
    let (mut frames, mut output, start) = begin().map_err(|error| error.to_string())?;
    started();
    let fps = u64::from(frames.plan.frame_rate.max(1));
    let (end, duration) = run((commands, held), &mut frames, &mut output, start, fps);
    let sound = output.stop_sound();
    let size = frames.plan.size;
    drop(frames);
    let why = match end {
        End::Discarded => return Ok(None),
        // To start can take seconds on a busy machine, with the bar already there.
        End::Stopped if duration.is_zero() => {
            return Err("Stopped before the first frame was captured. Record again.".into());
        }
        End::Stopped => None,
        End::GifLimit => Some(format!(
            "GIF recordings are limited to {} seconds.",
            GIF_LIMIT.as_secs()
        )),
        End::Interrupted(error) if duration.is_zero() => return Err(error.to_string()),
        End::Interrupted(error) => Some(error.to_string()),
    };
    let finished = output.finish(duration);
    let written = finished.is_ok();
    let failed = sound.and(finished).err().map(|error| error.to_string());
    Ok(Some(Taken {
        finished: written.then_some(size),
        why: why.or(failed),
    }))
}

enum End {
    Stopped,
    Discarded,
    GifLimit,
    Interrupted(Error),
}

pub(crate) enum Command {
    Stop(Instant),
    Discard,
}

/// Until a menu or a dialog that closed is gone from the screen.
pub(crate) const FADE: Duration = Duration::from_millis(300);

/// Since when the pictures wait, the user may be ending the recording, and when that is over.
#[derive(Clone, Default)]
pub(crate) struct Held(Arc<Mutex<(Option<Instant>, Option<Instant>)>>);

impl Held {
    fn since(&self) -> Option<Instant> {
        let mut held = self.0.lock().unwrap();
        if held.1.is_some_and(|over| over <= Instant::now()) {
            *held = (None, None);
        }
        held.0
    }
}

#[derive(Clone)]
pub(crate) struct Handle(Sender<Command>, pub Held);

impl Handle {
    pub fn stop(&self) {
        let at = self.1.since().unwrap_or_else(Instant::now);
        let _ = self.0.send(Command::Stop(at));
    }

    /// Between `true` and `false` the picture stands still, and an end is one of the beginning.
    pub fn hold(&self, on: bool) {
        self.1.since();
        let mut held = self.1.0.lock().unwrap();
        if on {
            held.0.get_or_insert_with(Instant::now);
            held.1 = None;
        } else if held.0.is_some() {
            held.1 = Some(Instant::now() + FADE);
        }
    }

    pub fn discard(&self) {
        let _ = self.0.send(Command::Discard);
    }
}

fn run(
    (commands, held): (&Receiver<Command>, &Held),
    frames: &mut Frames,
    output: &mut Output,
    start: Instant,
    fps: u64,
) -> (End, Duration) {
    let mut index = 0;
    let suspended = sleep_ticks();
    let gif = matches!(output, Output::Gif(..));
    let limit = gif.then_some(GIF_LIMIT.as_secs() * fps);
    loop {
        let at = Duration::from_nanos(index * 1_000_000_000 / fps);
        if let Some(end) = stopped(commands.try_recv(), start, at) {
            return end;
        }
        if sleep_ticks().saturating_sub(suspended) > 1_000_000 {
            return (
                End::Interrupted(Error::other("Computer slept during recording")),
                at,
            );
        }
        let clock_tick = (start.elapsed().as_nanos() * u128::from(fps) / 1_000_000_000) as u64;
        let refresh;
        (index, refresh) = capture_tick(gif, index, clock_tick);
        if limit.is_some_and(|limit| index >= limit) {
            return (End::GifLimit, GIF_LIMIT);
        }
        let at = Duration::from_nanos(index * 1_000_000_000 / fps);
        let next = Duration::from_nanos((index + 1) * 1_000_000_000 / fps);
        let changed = if refresh && held.since().is_none() {
            frames.update()
        } else {
            Ok(false)
        };
        if let Some(end) = stopped(commands.try_recv(), start, at) {
            return end;
        }
        if let Err(error) = changed.and_then(|changed| output.frame(frames, changed, at, next)) {
            return (frame_failure(commands, error), at);
        }
        index += 1;
        match commands.recv_timeout(next.saturating_sub(start.elapsed())) {
            Ok(Command::Discard) => return (End::Discarded, next),
            Ok(Command::Stop(time)) => return (End::Stopped, (time - start).min(next)),
            Err(RecvTimeoutError::Disconnected) => {
                return (End::Stopped, start.elapsed().min(next));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn sleep_ticks() -> u64 {
    unsafe {
        let awake = QueryUnbiasedInterruptTimePrecise();
        QueryInterruptTimePrecise().saturating_sub(awake)
    }
}

fn capture_tick(gif: bool, index: u64, clock_tick: u64) -> (u64, bool) {
    if gif {
        let index = index.max(clock_tick);
        (index, index != 0)
    } else {
        (index, index >= clock_tick)
    }
}

fn frame_failure(commands: &Receiver<Command>, error: Error) -> End {
    if matches!(commands.try_recv(), Ok(Command::Discard)) {
        End::Discarded
    } else {
        End::Interrupted(error)
    }
}

fn stopped(
    command: std::result::Result<Command, TryRecvError>,
    start: Instant,
    end: Duration,
) -> Option<(End, Duration)> {
    match command {
        Ok(Command::Discard) => Some((End::Discarded, end)),
        Ok(Command::Stop(time)) => Some((End::Stopped, (time - start).min(end))),
        Err(TryRecvError::Disconnected) => Some((End::Stopped, start.elapsed().min(end))),
        Err(TryRecvError::Empty) => None,
    }
}

enum Output {
    Gif(Writer),
    Mp4(Mp4),
}

impl Output {
    fn start_sound(&mut self) -> Result<()> {
        match self {
            Self::Mp4(mp4) => mp4.start_sound(),
            Self::Gif(_) => Ok(()),
        }
    }

    fn stop_sound(&mut self) -> Result<()> {
        match self {
            Self::Mp4(mp4) => mp4.stop_sound(),
            Self::Gif(_) => Ok(()),
        }
    }

    /// With the first picture in `frames`.
    fn start(
        frames: &mut Frames,
        settings: &Recording,
        path: &Path,
        silent: Rc<dyn Fn()>,
    ) -> Result<Self> {
        match settings.format {
            Format::Gif => {
                frames.first()?;
                let image = frames.image()?;
                Ok(Self::Gif(Writer::open(
                    path,
                    image,
                    Duration::ZERO,
                    settings.gif_max_width,
                )?))
            }
            Format::Mp4 => {
                let mp4 = Mp4::open(frames, settings, path, silent)?;
                frames.first()?;
                Ok(Self::Mp4(mp4))
            }
        }
    }

    fn frame(
        &mut self,
        frames: &mut Frames,
        changed: bool,
        at: Duration,
        next: Duration,
    ) -> Result<()> {
        match self {
            Self::Gif(writer) => {
                if changed && at != Duration::ZERO {
                    writer.picture(frames.image()?, at)?;
                }
                writer.advance(at)
            }
            Self::Mp4(mp4) => mp4.frame(frames, changed, at, next),
        }
    }

    fn finish(self, duration: Duration) -> Result<()> {
        match self {
            Self::Gif(writer) => writer.finish(duration.max(Duration::from_millis(20))),
            Self::Mp4(mp4) => mp4.finish(duration),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discard_wins_over_a_failed_write() {
        let (control, commands) = channel();
        control.send(Command::Discard).unwrap();
        assert!(matches!(
            frame_failure(&commands, Error::other("disk full")),
            End::Discarded
        ));
    }
}
