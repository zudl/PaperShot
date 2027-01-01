use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use papershot_core::settings::Recording;
use windows::Win32::Media::{Audio::*, MediaFoundation::*};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{Error, HSTRING};

use super::HOLD_LIMIT;
use super::mp4::{sample, ticks};

const RATE: u32 = 48_000;
const CHANNELS: u32 = 2;
const BLOCK: u32 = CHANNELS * 2;
const LATENCY: Duration = Duration::from_millis(40);
const DRIFT_FRAMES: u64 = RATE as u64 * LATENCY.as_millis() as u64 / 1000;

pub(super) struct Mix {
    inputs: Vec<Input>,
    origin: i64,
    written: i64,
    silent: Rc<dyn Fn()>,
}

#[derive(Clone, Copy, Default)]
struct CapturedFrame {
    raw_index: i64,
    pcm: [i16; 2],
}

impl CapturedFrame {
    fn before(self, cutoff: i64) -> [i16; 2] {
        if self.raw_index < cutoff {
            self.pcm
        } else {
            [0; 2]
        }
    }
}

fn output() -> windows::core::Result<IMMDevice> {
    unsafe {
        let endpoints: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        endpoints.GetDefaultAudioEndpoint(eRender, eConsole)
    }
}

pub fn has_output() -> bool {
    output().is_ok()
}

impl Mix {
    /// `silent`: the system sound is missing from here on; the recording goes on.
    pub fn open(settings: &Recording, silent: Rc<dyn Fn()>) -> windows::core::Result<Option<Self>> {
        if !settings.system_sound && settings.microphone.is_none() {
            return Ok(None);
        }
        unsafe {
            let endpoints: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let mut inputs = Vec::new();
            if settings.system_sound {
                match output().and_then(|device| Input::open(device, true)) {
                    Ok(input) => inputs.push(input),
                    Err(_) => silent(),
                }
            }
            if let Some(id) = &settings.microphone {
                let device = endpoints.GetDevice(&HSTRING::from(id));
                let input = device.and_then(|device| Input::open(device, false));
                inputs.push(input.map_err(|error| {
                    let why = "The microphone could not be started. Choose another or turn it off.";
                    Error::new(error.code(), why)
                })?);
            }
            if inputs.is_empty() {
                return Ok(None);
            }
            Ok(Some(Self {
                inputs,
                origin: 0,
                written: 0,
                silent,
            }))
        }
    }

    pub fn start(&mut self) -> windows::core::Result<()> {
        unsafe {
            let (mut counter, mut frequency) = (0, 0);
            QueryPerformanceFrequency(&mut frequency)?;
            QueryPerformanceCounter(&mut counter)?;
            self.origin = (i128::from(counter) * 10_000_000 / i128::from(frequency)) as i64;
            for input in &mut self.inputs {
                let started = input.client.Start();
                input.running = started.is_ok();
                input.survive(started, &*self.silent)?;
            }
        }
        Ok(())
    }

    pub fn stop(&mut self) -> windows::core::Result<()> {
        let mut result = Ok(());
        for input in &mut self.inputs {
            let stopped = input.stop();
            if !input.loopback {
                result = result.and(stopped);
            }
        }
        result
    }

    pub fn write(
        &mut self,
        writer: &IMFSinkWriter,
        stream: u32,
        now: Duration,
        until: Duration,
    ) -> std::io::Result<()> {
        self.collect(now).map_err(std::io::Error::other)?;
        if self.inputs.iter().any(|input| {
            !input.loopback && now.saturating_sub(input.last_packet) >= Duration::from_secs(3)
        }) {
            return Err(std::io::Error::other("The microphone stopped."));
        }
        self.flush(writer, stream, until.saturating_sub(LATENCY), until)
            .map_err(std::io::Error::other)
    }

    pub fn finish(
        &mut self,
        writer: &IMFSinkWriter,
        stream: u32,
        end: Duration,
    ) -> windows::core::Result<()> {
        let captured = self.collect(end);
        let flushed = self.flush(writer, stream, end, end);
        captured.and(flushed)
    }

    fn collect(&mut self, at: Duration) -> windows::core::Result<()> {
        for input in &mut self.inputs {
            if !input.lost {
                let received = input.receive(at, self.origin, self.written);
                input.survive(received, &*self.silent)?;
            }
        }
        Ok(())
    }

    fn flush(
        &mut self,
        writer: &IMFSinkWriter,
        stream: u32,
        end: Duration,
        cutoff: Duration,
    ) -> windows::core::Result<()> {
        let frame_index =
            |time: Duration| (time.as_nanos() * u128::from(RATE) / 1_000_000_000) as i64;
        let target = frame_index(end);
        let cutoff = frame_index(cutoff);
        let time = |frame| frame * 10_000_000 / i64::from(RATE);
        while self.written < target {
            let end = target.min(self.written + i64::from(RATE));
            let count = (end - self.written) as u32;
            unsafe {
                let buffer = MFCreateMemoryBuffer(count * BLOCK)?;
                let mut data = std::ptr::null_mut();
                buffer.Lock(&mut data, None, None)?;
                for index in 0..count as usize {
                    let [mut left, mut right] = [0i32; 2];
                    for input in &mut self.inputs {
                        let [l, r] = input.frames.pop_front().unwrap_or_default().before(cutoff);
                        left += i32::from(l);
                        right += i32::from(r);
                    }
                    let pcm =
                        |sample: i32| sample.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                    data.cast::<[i16; 2]>()
                        .add(index)
                        .write([pcm(left), pcm(right)]);
                }
                buffer.Unlock()?;
                buffer.SetCurrentLength(count * BLOCK)?;
                let sample = sample(&buffer, time(self.written), time(end) - time(self.written))?;
                self.written = end;
                writer.WriteSample(stream, &sample)?;
            }
        }
        Ok(())
    }

    pub fn pcm_type() -> windows::core::Result<IMFMediaType> {
        let kind = Self::media_type(&MFAudioFormat_PCM, RATE * BLOCK)?;
        unsafe { kind.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, BLOCK)? };
        Ok(kind)
    }

    pub fn aac_type() -> windows::core::Result<IMFMediaType> {
        let kind = Self::media_type(&MFAudioFormat_AAC, 16_000)?;
        unsafe {
            kind.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            kind.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        }
        Ok(kind)
    }

    fn media_type(
        subtype: &windows::core::GUID,
        bytes_per_sec: u32,
    ) -> windows::core::Result<IMFMediaType> {
        unsafe {
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
            kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
            kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            kind.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_sec)?;
            Ok(kind)
        }
    }
}

fn packet_start(timestamp: i64, previous_end: i64) -> i64 {
    if timestamp.abs_diff(previous_end) > DRIFT_FRAMES {
        timestamp
    } else {
        previous_end
    }
}

struct Input {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    next: i64,
    loopback: bool,
    last_packet: Duration,
    running: bool,
    lost: bool,
    frames: VecDeque<CapturedFrame>,
}

impl Input {
    fn open(device: IMMDevice, loopback: bool) -> windows::core::Result<Self> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: CHANNELS as u16,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * BLOCK,
                nBlockAlign: BLOCK as u16,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
            let capture = client.GetService()?;
            Ok(Self {
                client,
                capture,
                next: i64::MIN,
                loopback,
                last_packet: Duration::ZERO,
                running: false,
                lost: false,
                frames: VecDeque::new(),
            })
        }
    }

    /// Without the system sound the recording goes on: `result` of its device ends only itself.
    fn survive(
        &mut self,
        result: windows::core::Result<()>,
        silent: &dyn Fn(),
    ) -> windows::core::Result<()> {
        if self.loopback && result.is_err() {
            let _ = self.stop();
            self.lost = true;
            silent();
            return Ok(());
        }
        result
    }

    fn receive(&mut self, at: Duration, origin: i64, written: i64) -> windows::core::Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? != 0 {
                let (mut data, mut count, mut flags, mut qpc) = (std::ptr::null_mut(), 0, 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut count, &mut flags, None, Some(&mut qpc))?;
                let offset = qpc as i64 - origin;
                if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0
                    || offset.abs_diff(ticks(at)) >= 20_000_000
                {
                    self.capture.ReleaseBuffer(count)?;
                    continue;
                }
                self.last_packet = at;
                let timestamp = (offset * i64::from(RATE) + 9_999_999).div_euclid(10_000_000);
                let previous_end = self.next;
                let at_frame = packet_start(timestamp, previous_end);
                self.next = previous_end.max(at_frame + i64::from(count));
                if count != 0 && flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 {
                    let samples =
                        std::slice::from_raw_parts(data.cast::<[i16; 2]>(), count as usize);
                    for (index, channels) in samples.iter().enumerate() {
                        let frame = at_frame + index as i64;
                        if frame < previous_end {
                            continue;
                        }
                        let slot = frame - written;
                        if !(0..i64::from(RATE) * (HOLD_LIMIT.as_secs() as i64 + 3)).contains(&slot)
                        {
                            continue;
                        }
                        let slot = slot as usize;
                        if slot >= self.frames.len() {
                            self.frames.resize(slot + 1, CapturedFrame::default());
                        }
                        self.frames[slot] = CapturedFrame {
                            raw_index: timestamp + index as i64,
                            pcm: *channels,
                        };
                    }
                }
                self.capture.ReleaseBuffer(count)?;
            }
        }
        Ok(())
    }

    fn stop(&mut self) -> windows::core::Result<()> {
        if std::mem::take(&mut self.running) {
            unsafe { self.client.Stop() }
        } else {
            Ok(())
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_cuts_by_raw_time_even_if_the_packet_was_smoothed_earlier() {
        let stop = 480_240;
        let output_at = 479_520;
        let raw_start = 480_480;
        let pcm = [100, 200];
        assert!(output_at + 479 < stop);
        assert_eq!(
            CapturedFrame {
                raw_index: raw_start,
                pcm
            }
            .before(stop),
            [0, 0]
        );
        assert_eq!(
            CapturedFrame {
                raw_index: stop - 1,
                pcm
            }
            .before(stop),
            pcm
        );
        assert_eq!(
            CapturedFrame {
                raw_index: stop,
                pcm
            }
            .before(stop),
            [0, 0]
        );
    }
}
