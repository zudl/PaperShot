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
const HOLD_LIMIT: Duration = Duration::from_secs(60);

/// Since when the pictures wait, the user may be ending the recording, and when that is over.
#[derive(Clone, Default)]
pub(crate) struct Held(Arc<Mutex<(Option<Instant>, Option<Instant>)>>);

impl Held {
    fn snapshot(&self) -> (Instant, Option<Instant>) {
        let held = self.0.lock().unwrap();
        let now = Instant::now();
        (now, Self::since(*held, now))
    }

    fn since(held: (Option<Instant>, Option<Instant>), now: Instant) -> Option<Instant> {
        held.0.filter(|_| held.1.is_none_or(|over| now < over))
    }

    fn cutoff(since: Option<Instant>, now: Instant) -> Option<Instant> {
        since.filter(|since| now - *since < HOLD_LIMIT)
    }
}

#[derive(Clone)]
pub(crate) struct Handle(Sender<Command>, pub Held);

impl Handle {
    pub fn stop(&self) {
        let held = self.1.0.lock().unwrap();
        let now = Instant::now();
        let at = Held::cutoff(Held::since(*held, now), now).unwrap_or(now);
        let _ = self.0.send(Command::Stop(at));
    }

    /// Between `true` and `false` the picture stands still, and an end is one of the beginning.
    pub fn hold(&self, on: bool) {
        let mut held = self.1.0.lock().unwrap();
        let now = Instant::now();
        let since = Held::since(*held, now);
        if on {
            *held = (Some(since.unwrap_or(now)), None);
        } else if since.is_some() {
            held.1 = Some(now + FADE);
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
    let tick = |index| Duration::from_nanos(index * 1_000_000_000 / fps);
    let suspended = sleep_ticks();
    let gif = matches!(output, Output::Gif(..));
    let mut index = 0;
    let mut written = if gif { tick(1) } else { Duration::ZERO };
    let (mut end, mut duration) = loop {
        let waited = commands.recv_timeout(tick(index).saturating_sub(start.elapsed()));
        let (mut now, since) = held.snapshot();
        let mut cutoff = Held::cutoff(since, now);
        let mut safe_end = cutoff.unwrap_or(now).saturating_duration_since(start);
        let command = waited.or_else(|error| match error {
            RecvTimeoutError::Disconnected => Err(TryRecvError::Disconnected),
            RecvTimeoutError::Timeout => commands.try_recv(),
        });
        if let Some(end) = stopped(command, start, safe_end) {
            break end;
        }
        if sleep_ticks().saturating_sub(suspended) > 1_000_000 {
            break (
                End::Interrupted(Error::other("Computer slept during recording")),
                if gif { written } else { written.min(safe_end) },
            );
        }
        let clock_tick = ((now - start).as_nanos() * u128::from(fps) / 1_000_000_000) as u64;
        let refresh;
        (index, refresh) = capture_tick(gif || cutoff.is_some(), index, clock_tick);
        let at = tick(index);
        let next = tick(index + 1);
        if cutoff.is_none() && gif && at >= GIF_LIMIT {
            break (End::GifLimit, GIF_LIMIT);
        }
        let captured = if refresh && since.is_none() {
            let frame = frames.capture();
            let since;
            (now, since) = held.snapshot();
            cutoff = Held::cutoff(since, now);
            safe_end = cutoff.unwrap_or(now).saturating_duration_since(start);
            if let Some(end) = stopped(commands.try_recv(), start, safe_end) {
                break end;
            }
            since.is_none().then_some(frame)
        } else {
            None
        };
        let elapsed = now - start;
        let write = || {
            if let Output::Mp4(mp4) = output {
                if cutoff.is_some() {
                    return mp4.sound(elapsed, safe_end);
                }
                if written < at {
                    // The first held picture may still exist only in the capture texture.
                    mp4.frame(frames, false, written, at)?;
                    written = at;
                }
            }
            if cutoff.is_some() {
                return Ok(());
            }
            let changed = if let Some(frame) = captured {
                frames.update(frame?, now)?
            } else {
                false
            };
            output.frame(frames, changed, at, next)?;
            written = next;
            if let Output::Mp4(mp4) = output {
                mp4.sound(elapsed, at)?;
            }
            Ok(())
        };
        if let Err(error) = write() {
            let end = if gif { written } else { written.min(safe_end) };
            break (frame_failure(commands, error), end);
        }
        index += 1;
    };
    if gif {
        duration = duration.min(GIF_LIMIT);
    } else if matches!(end, End::Stopped)
        && let Output::Mp4(mp4) = output
        && written < duration
        && let Err(error) = mp4.frame(frames, false, written, duration)
    {
        (end, duration) = (End::Interrupted(error), written);
    }
    (end, duration)
}

fn sleep_ticks() -> u64 {
    unsafe {
        let awake = QueryUnbiasedInterruptTimePrecise();
        QueryInterruptTimePrecise().saturating_sub(awake)
    }
}

fn capture_tick(skip: bool, index: u64, clock_tick: u64) -> (u64, bool) {
    if skip {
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
    fallback: Duration,
) -> Option<(End, Duration)> {
    match command {
        Ok(Command::Discard) => Some((End::Discarded, Duration::ZERO)),
        Ok(Command::Stop(time)) => Some((End::Stopped, time.saturating_duration_since(start))),
        Err(TryRecvError::Disconnected) => Some((End::Stopped, fallback)),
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
