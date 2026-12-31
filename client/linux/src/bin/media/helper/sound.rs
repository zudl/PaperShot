//! What the computer plays and the microphone, mixed into one track.

use std::collections::VecDeque;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::ClockTime;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;
use papershot_core::editor::trim::SECOND;
use papershot_core::settings::Recording;
use papershot_linux::media::wire::Microphone;

use super::Pipeline;

const RATE: u64 = 48_000;
/// Sound comes this late.
const LATE: Duration = Duration::from_millis(300);
/// Smaller gaps are of the clocks and not of the sound.
const DRIFT: u64 = RATE * 40 / 1000;
/// A microphone delivers all the time, a muted one too.
const LOST: Duration = Duration::from_secs(3);
const OPENS: Duration = Duration::from_secs(2);
const STOPPED: &str = "The microphone stopped.";

pub fn microphones() -> io::Result<Vec<Microphone>> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Audio/Source"), None);
    monitor.start().map_err(io::Error::other)?;
    let microphone = |device: gst::Device| {
        let about = device.properties()?;
        let text = |name| about.get::<String>(name).ok();
        // PipeWire offers the same ones; what the computer plays is a source too.
        let played = text("device.class").is_some_and(|class| class == "monitor");
        if device.type_().name() != "GstPulseDevice" || played {
            return None;
        }
        Some(Microphone {
            id: text("node.name")?,
            name: device.display_name().into(),
            default: about.get("is-default") == Ok(true),
        })
    };
    let find = || -> Vec<_> {
        let devices = monitor.devices().into_iter();
        devices.filter_map(microphone).collect()
    };
    // Which one is the default comes after the list.
    let since = Instant::now();
    let mut found = find();
    while !found.iter().any(|one| one.default) && since.elapsed() < LATE {
        thread::sleep(Duration::from_millis(10));
        found = find();
    }
    monitor.stop();
    Ok(found)
}

struct Input {
    pipeline: Pipeline,
    source: gst::Element,
    sink: AppSink,
    microphone: bool,
    /// From `Mix::written` on.
    frames: VecDeque<[i16; 2]>,
    heard: Duration,
}

impl Input {
    fn open(device: &str, microphone: bool) -> io::Result<Self> {
        let pipeline = Pipeline::parse(&format!(
            "pulsesrc name=device ! audioconvert ! audioresample \
             ! audio/x-raw,format=S16LE,layout=interleaved,rate={RATE},channels=2 \
             ! appsink name=sink sync=false"
        ))?;
        let source: gst::Element = pipeline.element("device");
        source.set_property("device", device);
        source.set_property("client-name", env!("APP_NAME"));
        // By default that of the sound card: its times would not be those of the pictures.
        pipeline.0.use_clock(Some(&gst::SystemClock::obtain()));
        pipeline.state(gst::State::Playing)?;
        let input = Self {
            sink: pipeline.element("sink"),
            pipeline,
            source,
            microphone,
            frames: VecDeque::new(),
            heard: Duration::ZERO,
        };
        let since = Instant::now();
        while input.is_chosen().is_none() && since.elapsed() < OPENS {
            if let Some(error) = input.pipeline.failure() {
                return Err(error);
            }
            thread::sleep(Duration::from_millis(5));
        }
        if microphone && input.is_chosen() != Some(true) {
            return Err(io::Error::other(STOPPED));
        }
        Ok(input)
    }

    /// The system quietly takes another one when the chosen one is unplugged. `None`: not yet open.
    fn is_chosen(&self) -> Option<bool> {
        let [current, chosen] = ["current-device", "device"]
            .map(|property| self.source.property::<Option<String>>(property));
        let current = current.filter(|name| !name.is_empty())?;
        Some(Some(current) == chosen)
    }

    /// `origin`: the clock at the start of the recording. `written`: of the file, in frames.
    fn receive(&mut self, origin: ClockTime, written: u64, now: Duration) -> io::Result<()> {
        if self.microphone && self.is_chosen() == Some(false) {
            return Err(io::Error::other(STOPPED));
        }
        while let Some(sample) = self.sink.try_pull_sample(ClockTime::ZERO) {
            self.heard = now;
            let base = self.pipeline.0.base_time();
            let at = sample.buffer().and_then(|buffer| buffer.pts()).zip(base);
            let bytes = sample
                .buffer()
                .and_then(|buffer| buffer.map_readable().ok());
            if let (Some((at, base)), Some(bytes)) = (at, bytes) {
                let at = (at + base).nseconds() as i64 - origin.nseconds() as i64;
                let at = (i128::from(at) * i128::from(RATE) / i128::from(SECOND)) as i64;
                self.place(at - written as i64, bytes.as_chunks::<4>().0);
            }
        }
        self.pipeline.failure().map_or(Ok(()), Err)
    }

    /// `at`: from the first of `frames`.
    fn place(&mut self, at: i64, samples: &[[u8; 4]]) {
        let next = self.frames.len() as i64;
        let at = if at.abs_diff(next) > DRIFT { at } else { next };
        // From before the recording, or too late for it.
        let skipped = (next - at).max(0) as usize;
        if at > next {
            self.frames.resize(at as usize, [0; 2]);
        }
        let samples = samples.iter().skip(skipped);
        self.frames.extend(
            samples.map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])]),
        );
    }
}

pub struct Mix {
    inputs: Vec<Input>,
    origin: ClockTime,
    /// Frames.
    written: u64,
}

impl Mix {
    /// `silent`: the system sound is missing from here on; the recording goes on.
    pub fn open(settings: &Recording, silent: &dyn Fn()) -> io::Result<Self> {
        let mut inputs = Vec::new();
        if settings.system_sound {
            match Input::open("@DEFAULT_MONITOR@", false) {
                Ok(input) => inputs.push(input),
                Err(_) => silent(),
            }
        }
        if let Some(id) = &settings.microphone {
            let input = Input::open(id, true);
            inputs.push(input.map_err(|_| {
                io::Error::other(
                    "The microphone could not be started. Choose another one or turn it off.",
                )
            })?);
        }
        Ok(Self {
            inputs,
            ..Self::none()
        })
    }

    pub fn none() -> Self {
        Self {
            inputs: Vec::new(),
            origin: ClockTime::ZERO,
            written: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inputs.is_empty()
    }

    pub fn caps() -> gst::Caps {
        gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("layout", "interleaved")
            .field("rate", RATE as i32)
            .field("channels", 2)
            .build()
    }

    /// The time of the file begins now.
    pub fn start(&mut self) {
        self.origin = gst::SystemClock::obtain().time();
    }

    /// What is there up to `until`, and silence for the rest.
    pub fn take(
        &mut self,
        now: Duration,
        until: Duration,
        silent: &dyn Fn(),
    ) -> io::Result<Option<gst::Buffer>> {
        self.receive(now, silent)?;
        if self
            .inputs
            .iter()
            .any(|one| one.microphone && now.saturating_sub(one.heard) >= LOST)
        {
            return Err(io::Error::other(STOPPED));
        }
        Ok(self.mix(until.min(now.saturating_sub(LATE))))
    }

    /// The rest, once `take` has what was still on its way at the `end`.
    pub fn finish(&mut self, end: Duration, since_end: Duration) -> Option<Option<gst::Buffer>> {
        // A microphone that has just gone takes nothing with it.
        let _ = self.receive(end, &|| {});
        let left = frames(end).saturating_sub(self.written);
        let whole = self
            .inputs
            .iter()
            .all(|one| one.frames.len() as u64 >= left);
        (whole || since_end >= LATE).then(|| self.mix(end))
    }

    fn receive(&mut self, now: Duration, silent: &dyn Fn()) -> io::Result<()> {
        let mut result = Ok(());
        self.inputs.retain_mut(|input| {
            match input.receive(self.origin, self.written, now) {
                Err(error) if input.microphone => result = Err(error),
                Err(_) => {
                    silent();
                    return false;
                }
                Ok(()) => {}
            }
            true
        });
        result
    }

    fn mix(&mut self, until: Duration) -> Option<gst::Buffer> {
        let (from, to) = (self.written, frames(until));
        if to <= from {
            return None;
        }
        let mut bytes = Vec::with_capacity((to - from) as usize * 4);
        for _ in from..to {
            let mut sum = [0_i32; 2];
            for input in &mut self.inputs {
                let [left, right] = input.frames.pop_front().unwrap_or_default();
                sum = [sum[0] + i32::from(left), sum[1] + i32::from(right)];
            }
            for side in sum {
                let side = side.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
                bytes.extend_from_slice(&side.to_le_bytes());
            }
        }
        self.written = to;
        let time = |frames: u64| ClockTime::from_nseconds(frames * SECOND / RATE);
        let mut buffer = gst::Buffer::from_mut_slice(bytes);
        let new = buffer.get_mut().expect("not shared yet");
        new.set_pts(time(from));
        new.set_duration(time(to) - time(from));
        Some(buffer)
    }
}

fn frames(time: Duration) -> u64 {
    (time.as_nanos() * u128::from(RATE) / u128::from(SECOND)) as u64
}
