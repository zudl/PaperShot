use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use papershot_win::host::UiThread;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{HSTRING, Result};

use crate::screen::{Done, counter, failure};

const RATE: u32 = 48_000;
const LENGTH: u32 = RATE / 10;
const EVERY: Duration = Duration::from_millis(400);
const VOLUME: f64 = 16_000.0;
/// The mixer turns them down.
const LOUD: u16 = 1000;

/// Through the default output, until `stop`.
pub struct Beeps {
    ended: Arc<AtomicBool>,
    thread: JoinHandle<Result<Vec<u32>>>,
}

impl Beeps {
    pub fn start() -> Self {
        let ended = Arc::new(AtomicBool::new(false));
        let end = ended.clone();
        Self {
            ended,
            thread: thread::spawn(move || beep(&end)),
        }
    }

    /// When they began, on the counter.
    pub fn stop(self) -> Done<Vec<u32>> {
        self.ended.store(true, Ordering::Relaxed);
        let begun = self.thread.join().map_err(|_| failure("no beeps"))?;
        begun.map_err(failure)
    }
}

fn beep(ended: &AtomicBool) -> Result<Vec<u32>> {
    let _com = UiThread::new()?;
    let mut begun = Vec::new();
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        while !ended.load(Ordering::Relaxed) {
            let buffer = render.GetBuffer(LENGTH)?.cast::<i16>();
            for index in 0..LENGTH {
                let phase = f64::from(index) * 1000.0 / f64::from(RATE);
                let sample = (phase * std::f64::consts::TAU).sin() * VOLUME;
                buffer.add(index as usize).write(sample as i16);
            }
            render.ReleaseBuffer(LENGTH, 0)?;
            begun.push(counter());
            thread::sleep(EVERY);
        }
        client.Stop()?;
    }
    Ok(begun)
}

/// Where the beeps of a recording begin, in ms.
pub fn heard(path: &Path) -> Done<Vec<u32>> {
    let read = || -> Result<Vec<u32>> {
        let mut heard = Vec::new();
        let mut last = None::<i64>;
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), None)?;
            let sound = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(sound, true)?;
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            reader.SetCurrentMediaType(sound, None, &kind)?;
            let kind = reader.GetCurrentMediaType(sound)?;
            let channels = kind.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize;
            let rate = i64::from(kind.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?);
            loop {
                let (mut flags, mut at, mut sample) = (0, 0, None);
                let (to_flags, to_at) = (Some(&raw mut flags), Some(&raw mut at));
                reader.ReadSample(sound, 0, None, to_flags, to_at, Some(&mut sample))?;
                if let Some(sample) = sample {
                    let buffer = sample.ConvertToContiguousBuffer()?;
                    let (mut data, mut length) = (std::ptr::null_mut(), 0);
                    buffer.Lock(&mut data, None, Some(&mut length))?;
                    let pcm = std::slice::from_raw_parts(data.cast::<i16>(), length as usize / 2);
                    for (index, frame) in pcm.chunks_exact(channels).enumerate() {
                        if frame[0].unsigned_abs() > LOUD {
                            let time = at / 10_000 + index as i64 * 1000 / rate;
                            if last.is_none_or(|last| time - last > 100) {
                                heard.push(time as u32);
                            }
                            last = Some(time);
                        }
                    }
                    buffer.Unlock()?;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
            }
        }
        Ok(heard)
    };
    read().map_err(failure)
}

/// Of the default output, 0 when muted: a recording has the sound after it.
pub fn volume() -> Result<f32> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        if volume.GetMute()?.as_bool() {
            return Ok(0.0);
        }
        volume.GetMasterVolumeLevelScalar()
    }
}
