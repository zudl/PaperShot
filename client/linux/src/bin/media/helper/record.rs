//! From the stream of a monitor to a file.

use std::io;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::ClockTime;
use gstreamer_app::AppSink;
use gstreamer_video::prelude::*;
use gstreamer_video::{VideoFormat, VideoFrameRef, VideoInfo};
use papershot_core::canvas::Image;
use papershot_core::geometry::{PixelRect, PixelSize};
use papershot_core::gif;
use papershot_core::recorder::{GIF_LIMIT, HOLD, Plan};
use papershot_core::settings::{Format, Recording};
use papershot_linux::media::wire::{Answer, Order};

use super::mp4::{Layout, Pictures, Writer};
use super::sound::Mix;
use super::{Pipeline, tell};

/// For the first picture.
const PATIENCE: Duration = Duration::from_secs(10);
/// Until a menu or a dialog that closed is gone from the screen.
const FADE: Duration = Duration::from_millis(300);
/// The sound of a longer question is written: it would fill the memory.
const LONG: Duration = Duration::from_secs(60);

pub struct Screen {
    pipeline: Pipeline,
    sink: AppSink,
    area: PixelRect,
    /// Of the frames.
    size: Option<PixelSize>,
}

impl Screen {
    pub fn open(pipewire: i32, node: u32, area: PixelRect) -> io::Result<Self> {
        let pipeline = Pipeline::parse(&format!(
            "pipewiresrc name=screen fd={pipewire} path={node} \
             ! video/x-raw,format=(string){{BGRx,BGRA}} \
             ! appsink name=sink sync=false max-buffers=1 drop=true"
        ))?;
        // Else a stream that ends looks like a still screen.
        let source: gst::Element = pipeline.element("screen");
        if source.find_property("on-disconnect").is_some() {
            source.set_property_from_str("on-disconnect", "error");
        }
        pipeline.state(gst::State::Playing)?;
        Ok(Self {
            sink: pipeline.element("sink"),
            pipeline,
            area,
            size: None,
        })
    }

    /// The area of the last frame, when there is a new one.
    fn picture(&mut self) -> io::Result<Option<Image>> {
        if self.pipeline.failure().is_some() || self.sink.is_eos() {
            return Err(io::Error::other("The system stopped sharing the screen."));
        }
        let Some(sample) = self.sink.try_pull_sample(ClockTime::ZERO) else {
            return Ok(None);
        };
        let info = sample
            .caps()
            .and_then(|caps| VideoInfo::from_caps(caps).ok());
        let Some((buffer, info)) = sample.buffer().zip(info) else {
            return Ok(None);
        };
        // Some carry only a pointer.
        let Ok(frame) = VideoFrameRef::from_buffer_ref_readable(buffer, &info) else {
            return Ok(None);
        };
        let size = PixelSize {
            width: frame.width(),
            height: frame.height(),
        };
        if *self.size.get_or_insert(size) != size {
            return Err(io::Error::other("The size of the monitor changed."));
        }
        let area = self.area.within(size);
        if area.width < 2 || area.height < 2 {
            return Err(io::Error::other("The area is outside the monitor."));
        }
        self.area = area;
        let (left, row) = (area.x as usize * 4, area.width as usize * 4);
        let mut pixels = Vec::with_capacity(row * area.height as usize);
        let lines = frame.plane_data(0).map_err(io::Error::other)?;
        let lines = lines.chunks(frame.plane_stride()[0] as usize);
        for line in lines.skip(area.y as usize).take(area.height as usize) {
            pixels.extend_from_slice(&line[left..left + row]);
        }
        // Anything can be in the fourth byte.
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        let size = PixelSize {
            width: area.width,
            height: area.height,
        };
        Ok(Some(Image::new(size, pixels)))
    }
}

/// Since when the pictures wait, the user may be ending the recording, and when that is over.
#[derive(Default)]
struct Held(Option<Duration>, Option<Duration>);

impl Held {
    fn since(&mut self, now: Duration) -> Option<Duration> {
        if self.1.is_some_and(|over| over <= now) {
            *self = Self::default();
        }
        self.0
    }

    fn set(&mut self, on: bool, now: Duration) {
        self.since(now);
        if on {
            self.0.get_or_insert(now);
            self.1 = None;
        } else if self.0.is_some() {
            self.1 = Some(now + FADE);
        }
    }
}

enum Output {
    Movie(Writer, Option<Mix>),
    Gif(Box<gif::Writer>),
}

impl Output {
    fn open(
        plan: &Plan,
        settings: &Recording,
        file: &Path,
        first: &Image,
        mix: Option<Mix>,
    ) -> io::Result<Self> {
        if settings.format == Format::Gif {
            let writer = gif::Writer::open(file, first, Duration::ZERO, settings.gif_max_width)?;
            return Ok(Self::Gif(Box::new(writer)));
        }
        let frame_rate = u32::from(plan.frame_rate.max(1));
        let caps = VideoInfo::builder(VideoFormat::Bgrx, plan.area.width, plan.area.height)
            .fps(gst::Fraction::new(frame_rate as i32, 1))
            .build()
            .and_then(|info| info.to_caps())
            .map_err(io::Error::other)?;
        let pictures = Pictures::Raw {
            caps: &caps,
            size: plan.size,
            encoding: plan.encoding,
        };
        let sound = mix.as_ref().map(|_| Mix::caps());
        let mut writer = Writer::open(file, Layout::Fragments, &pictures, sound.as_deref())?;
        writer.picture(buffer(first, Duration::ZERO))?;
        Ok(Self::Movie(writer, mix))
    }

    /// `false`: the encoder is behind, and the picture is left out.
    fn picture(&mut self, picture: &Image, at: Duration) -> io::Result<bool> {
        match self {
            Self::Movie(writer, _) if writer.is_behind() => return Ok(false),
            Self::Movie(writer, _) => writer.picture(buffer(picture, at))?,
            Self::Gif(writer) => writer.picture(picture, at)?,
        }
        Ok(true)
    }

    /// Everything else until then.
    fn advance(&mut self, now: Duration, until: Duration) -> io::Result<()> {
        match self {
            Self::Movie(writer, mix) => {
                if let Some(mix) = mix
                    && let Some(sound) = mix.take(now, until, &silent)?
                {
                    writer.sound(sound)?;
                }
                writer.failure().map_or(Ok(()), Err)
            }
            Self::Gif(writer) => writer.advance(until),
        }
    }

    /// `last`: when `picture` was written.
    fn finish(self, file: &Path, picture: &Image, last: Duration, end: Duration) -> io::Result<()> {
        const MOMENT: Duration = Duration::from_millis(1);
        match self {
            Self::Movie(mut writer, mix) => {
                if let Some(sound) = mix.and_then(|mix| mix.finish(end)) {
                    writer.sound(sound)?;
                }
                // Else the file ends with the last change of the screen.
                writer.picture(buffer(
                    picture,
                    (last + MOMENT).max(end.saturating_sub(MOMENT)),
                ))?;
                writer.finish(file)
            }
            Self::Gif(writer) => writer.finish(end.max(last + MOMENT)),
        }
    }
}

fn buffer(picture: &Image, at: Duration) -> gst::Buffer {
    struct Pixels(std::sync::Arc<Vec<u8>>);
    impl AsRef<[u8]> for Pixels {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    let mut buffer = gst::Buffer::from_slice(Pixels(picture.pixels.clone()));
    let new = buffer.get_mut().expect("not shared yet");
    new.set_pts(ClockTime::from_nseconds(at.as_nanos() as u64));
    new.set_duration(ClockTime::from_mseconds(1));
    buffer
}

fn silent() {
    tell(&Answer::Silent);
}

/// How long the computer has slept since its start.
fn slept() -> Duration {
    let clock = |id| {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe { libc::clock_gettime(id, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    };
    clock(libc::CLOCK_BOOTTIME).saturating_sub(clock(libc::CLOCK_MONOTONIC))
}

/// Writes until the end.
pub fn run(
    mut screen: Screen,
    density: f64,
    settings: &Recording,
    file: &Path,
    orders: &Receiver<(Instant, Order)>,
) -> io::Result<Answer> {
    let mut mix = match settings.format {
        Format::Mp4 => Mix::open(settings, &silent)?,
        Format::Gif => None,
    };
    let mut held = Held::default();
    let opened = Instant::now();
    let mut picture = loop {
        if let Some(picture) = screen.picture()? {
            break picture;
        }
        match orders.recv_timeout(Duration::from_millis(5)) {
            Ok((_, Order::Hold(on))) => held.set(on, Duration::ZERO),
            Err(RecvTimeoutError::Timeout) if opened.elapsed() < PATIENCE => {}
            Err(RecvTimeoutError::Timeout) => {
                return Err(io::Error::other("The system is not sending screen frames."));
            }
            _ => return Ok(Answer::Discarded),
        }
    };
    let plan = Plan::new(screen.area, density, settings);
    if plan.area != screen.area {
        screen.area = plan.area;
        picture = cut(&picture, plan.area);
    }
    let start = Instant::now();
    if let Some(mix) = &mut mix {
        mix.start();
    }
    let mut output = Output::open(&plan, settings, file, &picture, mix)?;
    tell(&Answer::Started);

    let tick = Duration::from_secs(1) / u32::from(plan.frame_rate.max(1));
    let limit = (settings.format == Format::Gif).then_some(GIF_LIMIT);
    let asleep = slept();
    // When the last picture was written, and whether a newer one waits.
    let (mut last, mut waits) = (Duration::ZERO, false);
    let mut next = tick;
    let (end, why) = loop {
        let order = orders.recv_timeout(next.saturating_sub(start.elapsed()));
        match order {
            Ok((_, Order::Discard)) => return Ok(Answer::Discarded),
            Ok((at, Order::Hold(on))) => {
                held.set(on, at.saturating_duration_since(start));
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Ok((_, Order::Stop)) | Err(RecvTimeoutError::Disconnected) => {
                let at = order.map_or_else(|_| Instant::now(), |(at, _)| at);
                let now = at.saturating_duration_since(start);
                let since = held.since(now).filter(|since| now - *since < LONG);
                break (since.unwrap_or(now), None);
            }
            Ok(_) => continue,
        }
        let now = start.elapsed();
        while next <= now {
            next += tick;
        }
        if slept().saturating_sub(asleep) > Duration::from_millis(100) {
            break (now, Some("The computer slept during the recording.".into()));
        }
        if let Some(limit) = limit.filter(|limit| now >= *limit) {
            break (
                limit,
                Some(format!(
                    "GIF recordings are limited to {} seconds.",
                    limit.as_secs()
                )),
            );
        }
        let since = held.since(now);
        let written = (|| {
            if since.is_none() {
                if let Some(new) = screen.picture()? {
                    (picture, waits) = (new, true);
                }
                if (waits || now - last >= HOLD) && output.picture(&picture, now)? {
                    (last, waits) = (now, false);
                }
            }
            let until = since.filter(|since| now - *since < LONG).unwrap_or(now);
            output.advance(now, until)
        })();
        if let Err(error) = written {
            break (now, Some(error.to_string()));
        }
    };
    // Ended, or only asked about, before the first picture: it is from after the end.
    if end.is_zero() {
        return Ok(Answer::Discarded);
    }
    // Nothing is captured while the file is finished.
    drop(screen);
    let failed = output.finish(file, &picture, last, end).err();
    let gif = settings.format == Format::Gif && failed.is_none();
    Ok(Answer::Taken {
        // The index of an MP4 is still to come first.
        size: gif.then_some(plan.size),
        why: why.or(failed.map(|error| error.to_string())),
    })
}

/// The upper left of `picture`.
fn cut(picture: &Image, area: PixelRect) -> Image {
    let (row, size) = (
        area.width as usize * 4,
        PixelSize {
            width: area.width,
            height: area.height,
        },
    );
    let lines = picture.pixels.chunks(picture.size.width as usize * 4);
    let lines = lines.take(area.height as usize);
    Image::new(size, lines.flat_map(|line| &line[..row]).copied().collect())
}
