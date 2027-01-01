use std::io;
use std::path::Path;
use std::sync::Arc;

use papershot_core::canvas::Image;
use papershot_core::editor::trim::{Range, Stop, Timeline};
use papershot_core::geometry::PixelSize;
use papershot_core::gif;
use papershot_core::recorder::Encoding;
use papershot_core::recorder::mp4::drop_cut_fragment;
use windows::Win32::Foundation::{E_ABORT, E_UNEXPECTED};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, Interface};

pub(crate) use super::{MediaFoundation, attributes, stream};
use super::{
    VIDEO, encoded_type, h264_sample, native_types, read_tracks, reader, remux, video_type,
    write_indexed,
};

/// Nanoseconds in a unit of Media Foundation.
const TICK: u64 = 100;

pub struct Movie {
    /// Times of the pictures that need no earlier one.
    keys: Vec<u64>,
    bit_rate: u32,
}

impl Movie {
    fn key_at(&self, at: u64) -> u64 {
        self.keys[..self.keys.partition_point(|&key| key <= at)]
            .last()
            .copied()
            .unwrap_or(0)
    }
}

pub fn is_gif(path: &Path) -> bool {
    path.extension().is_some_and(|kind| kind == "gif")
}

/// Finishes a file cut by a kill. `InvalidData`: nothing of it can be played.
pub fn whole(path: &Path) -> io::Result<PixelSize> {
    if is_gif(path) {
        return gif::whole(path);
    }
    let fragmented = drop_cut_fragment(path)?;
    // From here on no error may look like an empty file: that one is deleted.
    let _mf = MediaFoundation::start().map_err(io::Error::other)?;
    if fragmented {
        remux(path).map_err(io::Error::other)?;
    }
    let size = reader(path, None).and_then(|reader| {
        let video = unsafe { reader.GetNativeMediaType(VIDEO, 0)? };
        frame_size(&video)
    });
    size.map_err(io::Error::other)
}

fn frame_size(kind: &IMFMediaType) -> windows::core::Result<PixelSize> {
    let packed = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE)? };
    Ok(PixelSize {
        width: (packed >> 32) as u32,
        height: packed as u32,
    })
}

/// The first picture, and the seconds of the recording.
pub fn still(path: &Path) -> io::Result<(Image, f64)> {
    let (picture, nanos) = if is_gif(path) {
        let first = gif::Preview::open(path)?.picture(0)?;
        (first, gif::timeline(path)?.range().end)
    } else {
        let _mf = MediaFoundation::start().map_err(io::Error::other)?;
        let reader = decoding(path).map_err(io::Error::other)?;
        let nanos = length(&reader).map_err(io::Error::other)?;
        (first_picture(&reader).map_err(io::Error::other)?, nanos)
    };
    Ok((picture, nanos as f64 / 1e9))
}

fn length(reader: &IMFSourceReader) -> windows::core::Result<u64> {
    let source = MF_SOURCE_READER_MEDIASOURCE.0 as u32;
    let ticks = unsafe { reader.GetPresentationAttribute(source, &MF_PD_DURATION)? };
    Ok(u64::try_from(&ticks)? * TICK)
}

/// Pictures at the times of `Timeline::thumbs`.
pub fn strip(
    path: &Path,
    timeline: &Timeline,
    movie: &Movie,
    stop: &Stop,
    shrink: impl Fn(&Image) -> Option<Image>,
) -> io::Result<Vec<Image>> {
    let _mf = MediaFoundation::start().map_err(io::Error::other)?;
    let pictures = || {
        let reader = decoding(path)?;
        let size = pictures_only(&reader)?;
        let mut strip = Vec::new();
        let (mut sought, mut last) = (None, None);
        for at in timeline.thumbs() {
            if stop.is_asked() {
                return Err(E_ABORT.into());
            }
            let key = movie.key_at(at);
            if sought != Some(key) {
                let start = PROPVARIANT::from((key / TICK) as i64);
                unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &start)? };
                sought = Some(key);
                last = None;
            }
            let at = (at / TICK) as i64;
            if last.as_ref().is_none_or(|(time, _)| *time < at) {
                let sample = sample_at(&reader, at, Some(stop))?;
                let time = unsafe { sample.GetSampleTime()? };
                last = Some((time, shrink(&picture(&sample, size)?)));
            }
            strip.extend(last.as_ref().unwrap().1.clone());
        }
        Ok(strip)
    };
    pictures().map_err(|error: windows::core::Error| io::Error::other(error))
}

pub fn pictures(path: &Path) -> io::Result<Vec<Image>> {
    let _mf = MediaFoundation::start().map_err(io::Error::other)?;
    let reader = decoding(path).map_err(io::Error::other)?;
    let size = pictures_only(&reader).map_err(io::Error::other)?;
    let mut pictures = Vec::new();
    while let Ok(picture) = next_picture(&reader, size) {
        pictures.push(picture);
    }
    Ok(pictures)
}

fn first_picture(reader: &IMFSourceReader) -> windows::core::Result<Image> {
    let size = pictures_only(reader)?;
    next_picture(reader, size)
}

fn pictures_only(reader: &IMFSourceReader) -> windows::core::Result<PixelSize> {
    unsafe {
        let video = reader.GetNativeMediaType(VIDEO, 0)?;
        let size = frame_size(&video)?;
        let output = video_type(&MFVideoFormat_RGB32, size, frame_rate(&video))?;
        reader.SetCurrentMediaType(VIDEO, None, &output)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        Ok(size)
    }
}

fn next_picture(reader: &IMFSourceReader, size: PixelSize) -> windows::core::Result<Image> {
    picture(&sample_at(reader, i64::MIN, None)?, size)
}

fn sample_at(
    reader: &IMFSourceReader,
    at: i64,
    stop: Option<&Stop>,
) -> windows::core::Result<IMFSample> {
    unsafe {
        loop {
            if stop.is_some_and(Stop::is_asked) {
                return Err(E_ABORT.into());
            }
            let (mut flags, mut sample) = (0, None);
            reader.ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if let Some(sample) = sample
                && sample.GetSampleTime()? >= at
            {
                return Ok(sample);
            }
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
                return Err(MF_E_INVALID_FILE_FORMAT.into());
            }
        }
    }
}

fn picture(sample: &IMFSample, size: PixelSize) -> windows::core::Result<Image> {
    unsafe {
        let stride = size.width as usize * 4;
        let mut pixels = vec![0; stride * size.height as usize];
        let buffer = sample.ConvertToContiguousBuffer()?.cast::<IMF2DBuffer>()?;
        let (mut first, mut pitch) = (std::ptr::null_mut(), 0);
        buffer.Lock2D(&mut first, &mut pitch)?;
        for (y, row) in pixels.chunks_exact_mut(stride).enumerate() {
            let from = first.offset(y as isize * pitch as isize);
            row.copy_from_slice(std::slice::from_raw_parts(from, stride));
        }
        buffer.Unlock2D()?;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        Ok(Image::new(size, pixels))
    }
}

fn decoding(path: &Path) -> windows::core::Result<IMFSourceReader> {
    let config = attributes(1)?;
    // The decoder gives whole blocks: 1088 lines for 1080. This cuts them.
    unsafe { config.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)? };
    reader(path, Some(&config))
}

fn frame_rate(video: &IMFMediaType) -> u32 {
    let packed = unsafe { video.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or_default();
    let (frames, seconds) = (packed >> 32, packed & 0xffff_ffff);
    let rate = (frames + seconds / 2).checked_div(seconds).unwrap_or(30);
    rate.clamp(1, 60) as u32
}

pub fn index(path: &Path) -> io::Result<(Timeline, Arc<Movie>)> {
    let _mf = MediaFoundation::start().map_err(io::Error::other)?;
    let mut frames = Vec::new();
    let mut bytes = 0;
    (|| unsafe {
        let reader = reader(path, None)?;
        let (video, _) = native_types(&reader)?;
        let h264 = video.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_H264;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        loop {
            let (mut flags, mut sample) = (0, None);
            reader.ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(MF_E_INVALID_FILE_FORMAT.into());
            }
            if let Some(sample) = sample {
                let time = sample.GetSampleTime()?.max(0) as u64;
                let end = time + sample.GetSampleDuration()?.max(0) as u64;
                let key = if h264 {
                    h264_sample(&sample)?.0
                } else {
                    sample.GetUINT32(&MFSampleExtension_CleanPoint) == Ok(1)
                };
                bytes += u64::from(sample.GetTotalLength()?);
                frames.push((time * TICK, end * TICK, key));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(());
            }
        }
    })()
    .map_err(|error: windows::core::Error| io::Error::other(error))?;
    frames.sort_unstable();
    let mut times: Vec<_> = frames.iter().map(|(time, ..)| *time).collect();
    let end = frames.last().map_or(0, |(_, end, _)| *end);
    times.push(end);
    let keys = frames.iter().filter(|(.., key)| *key);
    let movie = Movie {
        keys: keys.map(|(time, ..)| *time).collect(),
        bit_rate: (bytes * 8_000_000 / (end / 1000).max(1)).min(u32::MAX.into()) as u32,
    };
    Ok((Timeline::new(times)?, movie.into()))
}

/// The samples stay as they are when the first picture needs none before it. Else the pictures are
/// encoded again: a player could show what a mark in the file only hides.
pub fn trim(
    from: &Path,
    to: &Path,
    range: Range,
    movie: &Movie,
    pictures: usize,
    stop: &Stop,
) -> io::Result<()> {
    let _mf = MediaFoundation::start().map_err(io::Error::other)?;
    let untouched = movie.keys.binary_search(&range.start).is_ok();
    let source = if untouched {
        reader(from, None)
    } else {
        decoding(from)
    };
    let source = source.map_err(io::Error::other)?;
    let (video, audio) = native_types(&source).map_err(io::Error::other)?;
    let size = frame_size(&video).map_err(io::Error::other)?;
    let encoding = Encoding::again(size, frame_rate(&video), movie.bit_rate);
    let encoded = (!untouched).then(|| encoded(&source, &video, &encoding));
    let encoded = encoded.transpose().map_err(io::Error::other)?;
    let (stored, input, encoding) = match &encoded {
        Some([stored, input]) => (stored, input, Some(&encoding)),
        None => (&video, &video, None),
    };
    let hardware = attributes(1).map_err(io::Error::other)?;
    let allowed = super::hardware(size);
    unsafe { hardware.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, allowed) }
        .map_err(io::Error::other)?;
    let tracks = 1 + usize::from(audio.is_some());
    let key = movie.key_at(range.start);
    let copy = |writer: &_| copy_range(&source, writer, tracks, range, key, pictures, stop);
    let types = (stored, input, encoding);
    write_indexed(to, types, audio.as_ref(), Some(&hardware), Some(stop), copy)
}

/// The type in the file, and that of the decoded pictures, which `source` gives from here on.
fn encoded(
    source: &IMFSourceReader,
    video: &IMFMediaType,
    encoding: &Encoding,
) -> windows::core::Result<[IMFMediaType; 2]> {
    let (size, rate) = (frame_size(video)?, frame_rate(video));
    let stored = encoded_type(size, rate, encoding)?;
    let decoded = video_type(&MFVideoFormat_NV12, size, rate)?;
    unsafe {
        for colours in [
            &MF_MT_VIDEO_NOMINAL_RANGE,
            &MF_MT_YUV_MATRIX,
            &MF_MT_VIDEO_PRIMARIES,
            &MF_MT_TRANSFER_FUNCTION,
        ] {
            if let Ok(value) = video.GetUINT32(colours) {
                stored.SetUINT32(colours, value)?;
            }
        }
        source.SetCurrentMediaType(VIDEO, None, &decoded)?;
    }
    Ok([stored, decoded])
}

fn copy_range(
    source: &IMFSourceReader,
    writer: &IMFSinkWriter,
    tracks: usize,
    range: Range,
    key: u64,
    expected: usize,
    stop: &Stop,
) -> windows::core::Result<()> {
    let [start, end] = [range.start, range.end].map(|nanos| (nanos / TICK) as i64);
    let mut pictures = 0;
    unsafe { source.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from((key / TICK) as i64))? };
    read_tracks(source, tracks, |slot, sample| unsafe {
        if stop.is_asked() {
            return Err(E_ABORT.into());
        }
        let time = sample.GetSampleTime()?;
        if (start..end).contains(&time) {
            sample.SetSampleTime(time - start)?;
            writer.WriteSample(slot, sample)?;
            pictures += usize::from(slot == 0);
        }
        Ok(time >= end)
    })?;
    if pictures == 0 || pictures != expected {
        return Err(E_UNEXPECTED.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use windows::Win32::Media::MediaFoundation::MFCreateMemoryBuffer;

    use super::super::super::audio::Mix;
    use super::super::sample;
    use super::*;

    const SIZE: PixelSize = PixelSize {
        width: 128,
        height: 96,
    };
    const RATE: u32 = 10;
    const FRAME: i64 = 1_000_000;
    /// 1024 samples.
    const PACKET: i64 = 213_333;

    fn directory(name: &str) -> PathBuf {
        let name = format!("shot-{name}-{}", std::process::id());
        let directory = std::env::temp_dir().join(name);
        fs::create_dir(&directory).unwrap();
        directory
    }

    /// Every picture is one grey, lighter than the one before.
    fn film(path: &Path, frames: i64) {
        let _mf = MediaFoundation::start().unwrap();
        let [stored, input] = [&MFVideoFormat_H264, &MFVideoFormat_NV12]
            .map(|kind| video_type(kind, SIZE, RATE).unwrap());
        unsafe { stored.SetUINT32(&MF_MT_AVG_BITRATE, 1_000_000).unwrap() };
        let length = SIZE.width * SIZE.height;
        write_indexed(path, (&stored, &input, None), None, None, None, |writer| {
            for frame in 0..frames {
                unsafe {
                    let buffer = MFCreateMemoryBuffer(length * 3 / 2)?;
                    let mut data = std::ptr::null_mut();
                    buffer.Lock(&mut data, None, None)?;
                    data.write_bytes(40 + 8 * frame as u8, length as usize);
                    data.add(length as usize)
                        .write_bytes(128, length as usize / 2);
                    buffer.Unlock()?;
                    buffer.SetCurrentLength(length * 3 / 2)?;
                    writer.WriteSample(0, &sample(&buffer, frame * FRAME, FRAME)?)?;
                }
            }
            Ok(())
        })
        .unwrap();
    }

    fn add_sound(silent: &Path, path: &Path, frames: i64) {
        let _mf = MediaFoundation::start().unwrap();
        let source = reader(silent, None).unwrap();
        let (video, _) = native_types(&source).unwrap();
        let sound = Mix::aac_type().unwrap();
        // HEAACWAVEINFO without its first fields, then AAC-LC, 48 kHz, stereo.
        let config = [0, 0, 0x29, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x90];
        unsafe { sound.SetBlob(&MF_MT_USER_DATA, &config).unwrap() };
        write_indexed(
            path,
            (&sound, &sound, None),
            Some(&video),
            None,
            None,
            |writer| {
                for at in 0..frames * FRAME / PACKET {
                    unsafe {
                        let buffer = MFCreateMemoryBuffer(8)?;
                        buffer.SetCurrentLength(8)?;
                        writer.WriteSample(0, &sample(&buffer, at * PACKET, PACKET)?)?;
                    }
                }
                read_tracks(&source, 1, |_, sample| unsafe {
                    if sample.GetSampleTime()? == 5 * FRAME {
                        sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
                    }
                    writer.WriteSample(1, sample)?;
                    Ok(false)
                })
            },
        )
        .unwrap();
    }

    #[test]
    fn a_cut_begins_with_the_chosen_picture_and_has_nothing_from_before_it() {
        let directory = directory("cut");
        let [silent, film_file, middle, key, false_key] = [
            "silent.mp4",
            "film.mp4",
            "middle.tmp",
            "key.tmp",
            "false-key.tmp",
        ]
        .map(|name| directory.join(name));
        film(&silent, 20);
        add_sound(&silent, &film_file, 20);
        let (timeline, movie) = index(&film_file).unwrap();
        let grey = |file: &Path| i32::from(still(file).unwrap().0.pixels[0]);
        let at = |frame: u64| frame * FRAME as u64 * TICK;
        let cut = |to: &Path, start, end| {
            let range = Range {
                start: at(start),
                end: at(end),
            };
            let stop = Stop::default();
            trim(&film_file, to, range, &movie, (end - start) as usize, &stop).unwrap();
            let _mf = MediaFoundation::start().unwrap();
            let source = reader(to, None).unwrap();
            native_types(&source).unwrap();
            let sound = read_tracks(&source, 2, |_, _| Ok(false)).unwrap()[1];
            assert!(sound.end.abs_diff((end - start) as i64 * FRAME) <= 2 * PACKET as u64);
            (grey(to), index(to).unwrap().0.range())
        };
        let first = grey(&film_file);
        let (middle, of_middle) = cut(&middle, 7, 15);
        let (key, of_key) = cut(&key, 0, 5);
        let (false_key, of_false_key) = cut(&false_key, 5, 15);
        let stop = Stop::default();
        let thumbnails = strip(&film_file, &timeline, &movie, &stop, |image| {
            Some(image.clone())
        })
        .unwrap();
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(timeline.range().end, at(20));
        assert_eq!(movie.keys[0], 0);
        assert!(!movie.keys.contains(&at(5)));
        // 8 of the narrow range of video are 9 of the picture.
        assert!((middle - first - 7 * 9).abs() <= 6, "{first} {middle}");
        assert!((key - first).abs() <= 3, "{first} {key}");
        assert!(
            (false_key - first - 5 * 9).abs() <= 6,
            "{first} {false_key}"
        );
        assert_eq!((of_middle.start, of_middle.end), (0, at(8)));
        assert_eq!((of_key.start, of_key.end), (0, at(5)));
        assert_eq!((of_false_key.start, of_false_key.end), (0, at(10)));
        assert_eq!(thumbnails.len(), timeline.thumbs().count());
        for (image, time) in thumbnails.iter().zip(timeline.thumbs()) {
            let expected = first + 9 * timeline.frame_at(time) as i32;
            assert!((i32::from(image.pixels[0]) - expected).abs() <= 6);
        }
    }
}
