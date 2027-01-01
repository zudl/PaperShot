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
    /// From `Mix::written` on, each with how much later it was captured than its place says.
    frames: VecDeque<([i16; 2], i16)>,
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
        let (at, late) = if at.abs_diff(next) > DRIFT {
            (at, 0)
        } else {
            (next, (at - next) as i16)
        };
        // From before the recording, or too late for it.
        let skipped = (next - at).max(0) as usize;
        if at > next {
            self.frames.resize(at as usize, Default::default());
        }
        let samples = samples.iter().skip(skipped);
        self.frames.extend(samples.map(|&[a, b, c, d]| {
            let sides = [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])];
            (sides, late)
        }));
    }
}

pub struct Mix {
    inputs: Vec<Input>,
    origin: ClockTime,
    /// Frames.
    written: u64,
}

impl Mix {
    /// `silent`: the system sound is missing from here on; the recording goes on. `None`: no sound.
    pub fn open(settings: &Recording, silent: &dyn Fn()) -> io::Result<Option<Self>> {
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
                    "The microphone could not be started. Choose another or turn it off.",
                )
            })?);
        }
        Ok((!inputs.is_empty()).then_some(Self {
            inputs,
            origin: ClockTime::ZERO,
            written: 0,
        }))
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
        // The recording may end at `until`: what could be from after it waits.
        let until = frames(until);
        let to = frames(now.saturating_sub(LATE)).min(until.saturating_sub(DRIFT));
        Ok(self.mix(to, until))
    }

    /// The rest, with what was still on its way at the `end`.
    pub fn finish(mut self, end: Duration) -> Option<gst::Buffer> {
        let since = Instant::now();
        let to = frames(end);
        loop {
            // A microphone that has just gone takes nothing with it.
            let _ = self.receive(end, &|| {});
            let left = to.saturating_sub(self.written);
            let mut inputs = self.inputs.iter();
            if inputs.all(|one| one.frames.len() as u64 >= left) || since.elapsed() >= LATE {
                return self.mix(to, to);
            }
            thread::sleep(Duration::from_millis(5));
        }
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

    /// Up to `to`, without what was captured from `end` on.
    fn mix(&mut self, to: u64, end: u64) -> Option<gst::Buffer> {
        let from = self.written;
        if to <= from {
            return None;
        }
        let mut bytes = Vec::with_capacity((to - from) as usize * 4);
        for at in from..to {
            let mut sum = [0_i32; 2];
            for input in &mut self.inputs {
                let ([left, right], late) = input.frames.pop_front().unwrap_or_default();
                if at.saturating_add_signed(late.into()) >= end {
                    continue;
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_from_after_the_end_stays_out_also_when_it_was_moved_before_it() {
        gst::init().unwrap();
        let pipeline = Pipeline::parse("fakesrc name=device ! fakesink").unwrap();
        let mut input = Input {
            source: pipeline.element("device"),
            sink: AppSink::builder().build(),
            pipeline,
            microphone: true,
            frames: VecDeque::new(),
            heard: Duration::ZERO,
        };
        input.place(0, &[[1, 0, 1, 0]; 960]);
        // Captured from 1000 and 1440 on, written from 960 and 1200 on.
        input.place(1000, &[[2, 0, 2, 0]; 240]);
        input.place(1440, &[[3, 0, 3, 0]; 480]);
        let mut mix = Mix {
            inputs: vec![input],
            origin: ClockTime::ZERO,
            written: 0,
        };
        let written = mix.mix(1440, 1440).unwrap();
        let written = written.map_readable().unwrap();
        let count = |level| written.iter().filter(|byte| **byte == level).count();
        assert_eq!([count(1), count(2), count(3)], [1920, 480, 0]);
    }
}
