mod fast_start;
pub(crate) mod file;

use std::fs::{File, remove_file, rename};
use std::io::{Error, Result};
use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use papershot_core::editor::trim::Stop;
use papershot_core::geometry::PixelSize;
use papershot_core::recorder::Encoding;
use papershot_core::settings::Recording;
use windows::Win32::Foundation::{E_UNEXPECTED, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, Interface, PCWSTR, w};

use super::audio::Mix;
use super::frame::{Frames, texture};

pub(super) struct Mp4 {
    writer: IMFSinkWriter,
    sink: Sink,
    video: Video,
    surface: Option<IMFMediaBuffer>,
    mix: Option<Mix>,
    path: PathBuf,
    _mf: MediaFoundation,
}

impl Mp4 {
    /// Its time begins here.
    pub fn start_sound(&mut self) -> Result<()> {
        self.mix
            .as_mut()
            .map_or(Ok(()), |mix| mix.start().map_err(Error::other))
    }

    pub fn stop_sound(&mut self) -> Result<()> {
        self.mix
            .as_mut()
            .map_or(Ok(()), |mix| mix.stop().map_err(Error::other))
    }

    pub fn sound(&mut self, now: Duration, until: Duration) -> Result<()> {
        self.mix
            .as_mut()
            .map_or(Ok(()), |mix| mix.write(&self.writer, 1, now, until))
    }

    pub fn open(
        frames: &Frames,
        settings: &Recording,
        path: &Path,
        silent: Rc<dyn Fn()>,
    ) -> Result<Self> {
        let mf = MediaFoundation::start().map_err(Error::other)?;
        let size = frames.plan.size;
        let fps = u32::from(frames.plan.frame_rate.max(1));
        let encoding = frames.plan.encoding;
        let video = Video::new(frames, size, fps).map_err(Error::other)?;
        let mix = Mix::open(settings, silent).map_err(Error::other)?;
        let video_type = encoded_type(size, fps, &encoding).map_err(Error::other)?;
        set_colours(&video_type, size).map_err(Error::other)?;
        let audio_type = mix
            .as_ref()
            .map(|_| Mix::aac_type())
            .transpose()
            .map_err(Error::other)?;
        let sink =
            Sink::open(path, &video_type, audio_type.as_ref(), true).map_err(Error::other)?;
        let setup = (|| -> windows::core::Result<_> {
            let attributes = attributes(4)?;
            unsafe {
                let mut manager = None;
                let mut token = 0;
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                let manager = manager.ok_or(E_UNEXPECTED)?;
                manager.ResetDevice(&frames.device, token)?;
                attributes.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &manager)?;
                attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hardware(size))?;
                attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
                attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
                let writer = MFCreateSinkWriterFromMediaSink(&sink.0, &attributes)?;
                let input = self::video_type(&MFVideoFormat_NV12, size, fps)?;
                set_colours(&input, size)?;
                encode(&writer, &input, &encoding)?;
                if mix.is_some() {
                    writer.SetInputMediaType(1, &Mix::pcm_type()?, None)?;
                }
                writer.BeginWriting()?;
                Ok(writer)
            }
        })();
        let writer = match setup {
            Ok(streams) => streams,
            Err(error) => {
                drop(sink);
                let _ = remove_file(path);
                return Err(Error::other(error));
            }
        };
        Ok(Self {
            writer,
            sink,
            video,
            surface: None,
            mix,
            path: path.into(),
            _mf: mf,
        })
    }

    pub fn frame(
        &mut self,
        frames: &Frames,
        changed: bool,
        at: Duration,
        next: Duration,
    ) -> Result<()> {
        unsafe {
            let mut statistics = MF_SINK_WRITER_STATISTICS {
                cb: size_of::<MF_SINK_WRITER_STATISTICS>() as u32,
                ..Default::default()
            };
            self.writer
                .GetStatistics(0, &mut statistics)
                .map_err(Error::other)?;
            if statistics
                .qwNumSamplesReceived
                .saturating_sub(statistics.qwNumSamplesProcessed)
                > 24
            {
                return Err(Error::other("Video encoder cannot keep up"));
            }
            if changed || self.surface.is_none() {
                self.surface = Some(self.video.convert(frames).map_err(|error| {
                    Error::other(format!("Convert recording frame to NV12: {error}"))
                })?);
            }
            let sample = sample(
                self.surface.as_ref().unwrap(),
                ticks(at),
                ticks(next) - ticks(at),
            )
            .map_err(Error::other)?;
            self.writer
                .WriteSample(0, &sample)
                .map_err(|error| Error::other(format!("Write recording video frame: {error}")))?;
        }
        Ok(())
    }

    pub fn finish(self, duration: Duration) -> Result<()> {
        let Self {
            writer,
            sink,
            video,
            surface,
            mut mix,
            path,
            _mf,
        } = self;
        drop(surface);
        drop(video);
        let audio = if let Some(mix) = &mut mix {
            mix.finish(&writer, 1, duration).map_err(Error::other)
        } else {
            Ok(())
        };
        drop(mix);
        let finalized = unsafe { writer.Finalize() }.map_err(Error::other);
        drop(writer);
        drop(sink);
        finalized?;
        remux(&path)?;
        audio
    }
}

struct Video {
    input: ID3D11VideoProcessorInputView,
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    size: PixelSize,
}

impl Video {
    fn new(frames: &Frames, size: PixelSize, fps: u32) -> windows::core::Result<Self> {
        unsafe {
            let device = frames.device.cast::<ID3D11VideoDevice>()?;
            let context = frames.context.cast::<ID3D11VideoContext>()?;
            let rate = DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: frames.size.width,
                InputHeight: frames.size.height,
                OutputFrameRate: rate,
                OutputWidth: size.width,
                OutputHeight: size.height,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = device.CreateVideoProcessor(&enumerator, 0)?;
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input = None;
            device.CreateVideoProcessorInputView(
                &frames.texture,
                &enumerator,
                &desc,
                Some(&mut input),
            )?;
            let source = RECT {
                right: frames.size.width as i32,
                bottom: frames.size.height as i32,
                ..Default::default()
            };
            let dest = RECT {
                right: size.width as i32,
                bottom: size.height as i32,
                ..Default::default()
            };
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest));
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // Left to the driver, the full range can go into a file that players take for a narrow
            // one: light colours turn white.
            let full_rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &full_rgb);
            // The bits of `YCbCr_Matrix` (1: BT.709) and `Nominal_Range` (1: 16 to 235).
            let narrow = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: u32::from(is_hd(size)) << 2 | 1 << 4,
            };
            context.VideoProcessorSetOutputColorSpace(&processor, &narrow);
            Ok(Self {
                input: input.ok_or(E_UNEXPECTED)?,
                processor,
                enumerator,
                size,
            })
        }
    }

    fn convert(&self, frames: &Frames) -> windows::core::Result<IMFMediaBuffer> {
        unsafe {
            let surface = texture(
                &frames.device,
                self.size,
                DXGI_FORMAT_NV12,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET.0 as u32,
                0,
            )?;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut output = None;
            frames
                .device
                .cast::<ID3D11VideoDevice>()?
                .CreateVideoProcessorOutputView(
                    &surface,
                    &self.enumerator,
                    &desc,
                    Some(&mut output),
                )?;
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
                ..Default::default()
            };
            let mut stream = [stream];
            let result = frames
                .context
                .cast::<ID3D11VideoContext>()?
                .VideoProcessorBlt(&self.processor, &output.ok_or(E_UNEXPECTED)?, 0, &stream);
            ManuallyDrop::drop(&mut stream[0].pInputSurface);
            result?;
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &surface, 0, false)?;
            let bytes = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
            buffer.SetCurrentLength(bytes)?;
            Ok(buffer)
        }
    }
}

struct Sink(IMFMediaSink);

impl Sink {
    fn open(
        path: &Path,
        video: &IMFMediaType,
        audio: Option<&IMFMediaType>,
        fragmented: bool,
    ) -> windows::core::Result<Self> {
        let filename = wide(path);
        unsafe {
            let stream = MFCreateFile(
                MF_ACCESSMODE_READWRITE,
                MF_OPENMODE_FAIL_IF_EXIST,
                MF_FILEFLAGS_NONE,
                PCWSTR(filename.as_ptr()),
            )?;
            let result = (|| {
                if fragmented {
                    let sink = Self(MFCreateFMPEG4MediaSink(&stream, video, audio)?);
                    let attrs = sink.0.cast::<IMFAttributes>()?;
                    attrs.SetUINT64(&MF_MPEG4SINK_MIN_FRAGMENT_DURATION, 20_000_000)?;
                    Ok(sink)
                } else {
                    Ok(Self(MFCreateMPEG4MediaSink(&stream, video, audio)?))
                }
            })();
            if result.is_err() {
                drop(stream);
                let _ = remove_file(path);
            }
            result
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Shutdown() };
    }
}

#[derive(Clone, Copy, Default)]
struct Track {
    count: u64,
    bytes: u64,
    start: i64,
    end: i64,
}

fn check_tracks(expected: &[Track], actual: &[Track]) -> bool {
    // The source and replacement can round timestamps to different MP4 track timescales.
    expected.len() == actual.len()
        && expected.iter().zip(actual).all(|(expect, track)| {
            expect.count != 0
                && expect.count == track.count
                && expect.bytes == track.bytes
                && expect.start.abs_diff(track.start) <= 1_000
                && expect.end.abs_diff(track.end) <= 1_000
        })
}

#[cfg(test)]
#[test]
fn replacement_rejects_missing_or_truncated_samples() {
    let source = Track {
        count: 10,
        bytes: 1000,
        start: 0,
        end: 3_333_333,
    };
    assert!(check_tracks(&[source], &[source]));
    assert!(!check_tracks(&[source], &[Track { count: 9, ..source }]));
    assert!(!check_tracks(
        &[source],
        &[Track {
            bytes: 999,
            ..source
        }]
    ));
    assert!(!check_tracks(
        &[source],
        &[Track {
            end: 3_000_000,
            ..source
        }]
    ));
}

fn remux(path: &Path) -> Result<()> {
    let indexed = beside(path, "indexed.tmp");
    let result = (|| {
        let reader = reader(path, None).map_err(Error::other)?;
        let (video, audio) = native_types(&reader).map_err(Error::other)?;
        let tracks = 1 + usize::from(audio.is_some());
        let expected = write_indexed(
            &indexed,
            (&video, &video, None),
            audio.as_ref(),
            None,
            None,
            |writer| {
                read_tracks(&reader, tracks, |stream, sample| unsafe {
                    writer.WriteSample(stream, sample)?;
                    Ok(false)
                })
            },
        )?;
        drop(reader);
        let actual = self::reader(&indexed, None)
            .and_then(|reader| read_tracks(&reader, tracks, |_, _| Ok(false)))
            .map_err(Error::other)?;
        if !check_tracks(&expected[..tracks], &actual[..tracks]) {
            return Err(Error::other("MP4 remux sample verification failed"));
        }
        rename(&indexed, path)
    })();
    if result.is_err() {
        let _ = remove_file(&indexed);
    }
    result
}

/// The start of the app sweeps `.tmp` files; one with the ending of a recording it would take for
/// one.
fn beside(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".");
    name.push(ending);
    name.into()
}

/// By its contents: a temporary file has another ending.
fn reader(
    path: &Path,
    attributes: Option<&IMFAttributes>,
) -> windows::core::Result<IMFSourceReader> {
    unsafe { MFCreateSourceReaderFromByteStream(&stream(path)?, attributes) }
}

pub(crate) fn stream(path: &Path) -> windows::core::Result<IMFByteStream> {
    let name = wide(path);
    unsafe {
        let stream = MFCreateFile(
            MF_ACCESSMODE_READ,
            MF_OPENMODE_FAIL_IF_NOT_EXIST,
            MF_FILEFLAGS_NONE,
            PCWSTR(name.as_ptr()),
        )?;
        stream
            .cast::<IMFAttributes>()?
            .SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/mp4"))?;
        Ok(stream)
    }
}

/// The tracks of a file have no fixed order.
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

/// For each stream of `reader`, that of a writer: 0 is the video, 1 the sound.
fn slots(reader: &IMFSourceReader, tracks: usize) -> windows::core::Result<Vec<u32>> {
    let slot = |stream| unsafe {
        let kind = reader.GetNativeMediaType(stream, 0)?.GetMajorType()?;
        Ok(u32::from(kind != MFMediaType_Video))
    };
    (0..tracks as u32).map(slot).collect()
}

/// Of the video, and of the sound if there is any. The reader gives the samples as they are.
fn native_types(
    reader: &IMFSourceReader,
) -> windows::core::Result<(IMFMediaType, Option<IMFMediaType>)> {
    unsafe {
        let video = reader.GetNativeMediaType(VIDEO, 0)?;
        reader.SetCurrentMediaType(VIDEO, None, &video)?;
        let audio = reader.GetNativeMediaType(AUDIO, 0).ok();
        if let Some(audio) = &audio {
            reader.SetCurrentMediaType(AUDIO, None, audio)?;
        }
        Ok((video, audio))
    }
}

/// Makes the MP4 `to` of the samples `fill` writes, index first. `video`: in the file, as written,
/// and how to encode it.
fn write_indexed<T>(
    to: &Path,
    video: (&IMFMediaType, &IMFMediaType, Option<&Encoding>),
    audio: Option<&IMFMediaType>,
    attributes: Option<&IMFAttributes>,
    stop: Option<&Stop>,
    fill: impl FnOnce(&IMFSinkWriter) -> windows::core::Result<T>,
) -> Result<T> {
    let temp = beside(to, "plain.tmp");
    let (stored, input, encoding) = video;
    let written = (|| unsafe {
        let sink = Sink::open(&temp, stored, audio, false)?;
        let writer = MFCreateSinkWriterFromMediaSink(&sink.0, attributes)?;
        match encoding {
            Some(encoding) => encode(&writer, input, encoding)?,
            None => writer.SetInputMediaType(0, input, None)?,
        }
        if let Some(audio) = audio {
            writer.SetInputMediaType(1, audio, None)?;
        }
        writer.BeginWriting()?;
        let filled = fill(&writer)?;
        writer.Finalize()?;
        Ok(filled)
    })()
    .map_err(|error: windows::core::Error| Error::other(error));
    // MF_MPEG4SINK_MOOV_BEFORE_MDAT can overwrite the start of mdat.
    let result = written.and_then(|filled| {
        let output = File::create_new(to)?;
        fast_start::relocate(&temp, output, stop).inspect_err(|_| {
            let _ = remove_file(to);
        })?;
        Ok(filled)
    });
    let _ = remove_file(&temp);
    result
}

/// `consume`: `true` when it wants no more of the stream.
fn read_tracks(
    reader: &IMFSourceReader,
    tracks: usize,
    mut consume: impl FnMut(u32, &IMFSample) -> windows::core::Result<bool>,
) -> windows::core::Result<[Track; 2]> {
    let slots = slots(reader, tracks)?;
    let h264 = unsafe {
        reader.GetCurrentMediaType(VIDEO)?.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_H264
    };
    let mut remaining = tracks;
    let mut summary = [Track::default(); 2];
    unsafe {
        while remaining != 0 {
            let (mut stream, mut flags, mut sample) = (0, 0, None);
            reader.ReadSample(
                MF_SOURCE_READER_ANY_STREAM.0 as u32,
                0,
                Some(&mut stream),
                Some(&mut flags),
                None,
                Some(&mut sample),
            )?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 || stream as usize >= tracks {
                return Err(MF_E_INVALID_FILE_FORMAT.into());
            }
            let mut done = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
            if let Some(sample) = sample {
                let slot = slots[stream as usize];
                let track = &mut summary[slot as usize];
                let bytes = sample.GetTotalLength()?;
                let start = sample.GetSampleTime()?;
                let end = start.saturating_add(sample.GetSampleDuration()?);
                if bytes == 0 {
                    return Err(MF_E_INVALID_FILE_FORMAT.into());
                }
                let bytes = if slot == 0 && h264 {
                    let (idr, bytes) = h264_sample(&sample)?;
                    sample.SetUINT32(&MFSampleExtension_CleanPoint, u32::from(idr))?;
                    bytes
                } else {
                    bytes
                };
                track.start = if track.count == 0 {
                    start
                } else {
                    track.start.min(start)
                };
                track.count += 1;
                track.bytes += u64::from(bytes);
                track.end = track.end.max(end);
                done |= consume(slot, &sample)?;
            }
            if done {
                reader.SetStreamSelection(stream, false)?;
                remaining -= 1;
            }
        }
    }
    Ok(summary)
}

fn h264_sample(sample: &IMFSample) -> windows::core::Result<(bool, u32)> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
    let (mut data, mut bytes) = (std::ptr::null_mut(), 0);
    unsafe {
        buffer.Lock(&mut data, None, Some(&mut bytes))?;
        let (mut idr, mut payload) = (false, 0);
        if bytes >= 4 {
            let data = std::slice::from_raw_parts(data, bytes as usize);
            let mut nals = data
                .windows(4)
                .enumerate()
                .filter(|(_, nal)| nal[..3] == [0, 0, 1])
                .peekable();
            while let Some((at, nal)) = nals.next() {
                let kind = nal[3] & 31;
                idr |= kind == 5;
                // The reader can prepend SPS/PPS at declared clean points.
                if !matches!(kind, 7 | 8) {
                    let end = nals.peek().map_or(data.len(), |&(next, _)| {
                        next - usize::from(next > 0 && data[next - 1] == 0)
                    });
                    payload += (end - (at + 3)) as u32;
                }
            }
        }
        buffer.Unlock()?;
        Ok((idr, payload))
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub(crate) fn attributes(capacity: u32) -> windows::core::Result<IMFAttributes> {
    let mut value = None;
    unsafe { MFCreateAttributes(&mut value, capacity)? };
    value.ok_or(E_UNEXPECTED.into())
}

/// Whether a graphics card may encode pictures of `size`. Below 128 pixels a side the encoder of a
/// Radeon 780M ends the process with a division by zero; that of Windows takes them.
fn hardware(size: PixelSize) -> u32 {
    (size.width.min(size.height) >= 160).into()
}

fn video_type(subtype: &GUID, size: PixelSize, fps: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        kind.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(size.width) << 32) | u64::from(size.height),
        )?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(kind)
    }
}

/// H.264 as it goes into the file.
fn encoded_type(
    size: PixelSize,
    fps: u32,
    encoding: &Encoding,
) -> windows::core::Result<IMFMediaType> {
    let kind = video_type(&MFVideoFormat_H264, size, fps)?;
    unsafe {
        kind.SetUINT32(&MF_MT_AVG_BITRATE, encoding.most.clamp(250_000, 45_000_000))?;
        kind.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
    }
    Ok(kind)
}

/// Pictures of the type `input` are encoded for the first track.
fn encode(
    writer: &IMFSinkWriter,
    input: &IMFMediaType,
    encoding: &Encoding,
) -> windows::core::Result<()> {
    let set = |mode: Option<eAVEncCommonRateControlMode>, floor: bool| unsafe {
        let config = attributes(5)?;
        config.SetUINT32(&CODECAPI_AVEncMPVGOPSize, encoding.whole_after)?;
        // That of Windows would delay all pictures by one: a cut would not begin at 0.
        config.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
        if let Some(mode) = mode {
            config.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, mode.0 as u32)?;
            config.SetUINT32(&CODECAPI_AVEncCommonMaxBitRate, encoding.most)?;
        }
        if floor {
            config.SetUINT32(&CODECAPI_AVEncVideoMinQP, encoding.finest.into())?;
        }
        writer.SetInputMediaType(0, input, &config)
    };
    // Left to itself, the encoder of a Radeon fills a still picture up to the whole rate. The first
    // mode is what that of Windows does anyway. Not every graphics card knows it, or the floor.
    let free = Some(eAVEncCommonRateControlMode_UnconstrainedVBR);
    let capped = Some(eAVEncCommonRateControlMode_PeakConstrainedVBR);
    set(free, true)
        .or_else(|_| set(free, false))
        .or_else(|_| set(capped, false))
        .or_else(|_| set(None, false))
}

/// The encoder leaves the matrix out of the file, and the players of Windows go by the height: BT.709
/// above this, else BT.601.
fn is_hd(size: PixelSize) -> bool {
    size.height > 576
}

fn set_colours(video: &IMFMediaType, size: PixelSize) -> windows::core::Result<()> {
    let matrix = if is_hd(size) {
        MFVideoTransferMatrix_BT709
    } else {
        MFVideoTransferMatrix_BT601
    };
    unsafe {
        video.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        video.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32)?;
        video.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        video.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
    }
}

pub(super) fn ticks(time: Duration) -> i64 {
    (time.as_nanos() / 100) as i64
}

pub(super) fn sample(
    buffer: &IMFMediaBuffer,
    time: i64,
    duration: i64,
) -> windows::core::Result<IMFSample> {
    unsafe {
        let sample = MFCreateSample()?;
        sample.AddBuffer(buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

pub(crate) struct MediaFoundation;

impl MediaFoundation {
    pub fn start() -> windows::core::Result<Self> {
        super::apartment()?;
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}
