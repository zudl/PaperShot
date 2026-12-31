//! Writes and reads MP4: H.264 without reordered pictures, and one track of AAC.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use gstreamer as gst;
use gstreamer::ClockTime;
use gstreamer::prelude::*;
use gstreamer_app::{AppSink, AppSrc};
use gstreamer_video::{DownstreamForceKeyUnitEvent, VideoInfo};
use papershot_core::editor::trim::{Range, SECOND};
use papershot_core::geometry::PixelSize;
use papershot_core::recorder::{Encoding, WHOLE_AFTER};
use papershot_linux::media::wire::Answer;

use super::{Pipeline, path};

/// In the order they are tried. Of the system: none is shipped.
pub const ENCODERS: [&str; 3] = ["vah264enc", "x264enc", "openh264enc"];
pub const SOUND_ENCODERS: [&str; 2] = ["avenc_aac", "voaacenc"];
/// The most a kill loses, with `HOLD` on top.
const FRAGMENT: u64 = 2 * SECOND;
/// Pictures that wait for the encoder.
const QUEUE: u64 = 4;

pub enum Pictures<'a> {
    Raw {
        caps: &'a gst::CapsRef,
        size: PixelSize,
        encoding: Encoding,
    },
    Encoded(&'a gst::CapsRef),
}

pub enum Layout {
    /// Playable after a kill.
    Fragments,
    IndexFirst,
}

pub struct Writer {
    pipeline: Pipeline,
    pictures: AppSrc,
    sound: Option<AppSrc>,
    /// When the next whole picture is due; `None`: they are encoded already.
    key: Option<u64>,
}

impl Writer {
    /// `sound`: samples or AAC.
    pub fn open(
        file: &Path,
        layout: Layout,
        pictures: &Pictures,
        sound: Option<&gst::CapsRef>,
    ) -> io::Result<Self> {
        const WAITS: &str = "queue max-size-buffers=0 max-size-bytes=0 max-size-time=0";
        let source = "format=time max-bytes=0";
        let (caps, encode) = match pictures {
            Pictures::Raw {
                caps,
                size,
                encoding,
            } => {
                let PixelSize { width, height } = size;
                let encoder = encoder(*size, encoding)?;
                let encode = format!(
                    "! videoconvertscale ! video/x-raw,format=(string){{NV12,I420}},\
                     width={width},height={height},pixel-aspect-ratio=1/1,colorimetry=bt709 \
                     ! {encoder}"
                );
                (*caps, encode)
            }
            Pictures::Encoded(caps) => (*caps, String::new()),
        };
        let mut description = format!(
            "mp4mux name=mux ! filesink name=file buffer-mode=unbuffered \
             appsrc name=pictures {source} max-buffers=0 {encode} ! h264parse \
             ! video/x-h264,stream-format=avc,alignment=au ! {WAITS} ! mux."
        );
        if let Some(caps) = sound {
            let raw = caps
                .structure(0)
                .is_some_and(|caps| caps.name() == "audio/x-raw");
            let encode = if raw {
                let there = |name: &&str| gst::ElementFactory::find(name).is_some();
                let encoder = SOUND_ENCODERS.into_iter().find(there);
                let encoder =
                    encoder.ok_or_else(|| io::Error::other("There is no AAC encoder."))?;
                format!("! audioconvert ! {encoder} bitrate=160000 ! aacparse")
            } else {
                String::new()
            };
            description +=
                &format!(" appsrc name=sound {source} max-buffers=0 {encode} ! {WAITS} ! mux.");
        }
        let pipeline = Pipeline::parse(&description)?;
        pipeline
            .element::<gst::Element>("file")
            .set_property("location", path(file)?);
        let mux: gst::Element = pipeline.element("mux");
        match layout {
            Layout::Fragments => {
                mux.set_property("fragment-duration", (FRAGMENT / 1_000_000) as u32)
            }
            Layout::IndexFirst => {
                mux.set_property("faststart", true);
                // By default in `/tmp`, which may be memory.
                let beside = file.with_extension("pictures.tmp");
                mux.set_property("faststart-file", path(&beside)?);
            }
        }
        let source: AppSrc = pipeline.element("pictures");
        source.set_caps(Some(&caps.to_owned()));
        let sound = sound.map(|caps| {
            let source: AppSrc = pipeline.element("sound");
            source.set_caps(Some(&caps.to_owned()));
            source
        });
        pipeline.state(gst::State::Playing)?;
        Ok(Self {
            pipeline,
            pictures: source,
            sound,
            key: matches!(pictures, Pictures::Raw { .. }).then_some(0),
        })
    }

    /// The encoder is too slow: the next picture would have to wait.
    pub fn is_behind(&self) -> bool {
        self.pictures.property::<u64>("current-level-buffers") >= QUEUE
    }

    pub fn failure(&self) -> Option<io::Error> {
        self.pipeline.failure()
    }

    /// Waits for the encoder. `block` of the source would wait for one that has failed too.
    pub fn picture(&mut self, picture: gst::Buffer) -> io::Result<()> {
        while self.is_behind() {
            if let Some(error) = self.failure() {
                return Err(error);
            }
            thread::sleep(Duration::from_millis(1));
        }
        let at = picture.pts().map_or(0, ClockTime::nseconds);
        if let Some(due) = self.key.filter(|due| at >= *due) {
            // By time: the encoder counts pictures, and a still screen has few.
            if due > 0 {
                let event = DownstreamForceKeyUnitEvent::builder().running_time(picture.pts());
                self.pictures.send_event(event.build());
            }
            self.key = Some(at + WHOLE_AFTER.as_nanos() as u64);
        }
        let pushed = self.pictures.push_buffer(picture);
        pushed.map(drop).map_err(|error| self.pipeline.why(error))
    }

    pub fn sound(&self, sound: gst::Buffer) -> io::Result<()> {
        let Some(track) = &self.sound else {
            return Ok(());
        };
        let pushed = track.push_buffer(sound);
        pushed.map(drop).map_err(|error| self.pipeline.why(error))
    }

    pub fn finish(self, file: &Path) -> io::Result<()> {
        for track in [Some(&self.pictures), self.sound.as_ref()]
            .into_iter()
            .flatten()
        {
            let ended = track.end_of_stream();
            ended.map_err(|error| self.pipeline.why(error))?;
        }
        self.pipeline.wait(gst::MessageType::Eos)?;
        drop(self);
        File::open(file)?.sync_all()
    }
}

/// The first one of `ENCODERS` that takes such pictures, with its settings.
fn encoder(size: PixelSize, encoding: &Encoding) -> io::Result<String> {
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", gst::List::new(["NV12", "I420"]))
        .field("width", size.width as i32)
        .field("height", size.height as i32)
        .build();
    for name in ENCODERS {
        let factory = gst::ElementFactory::find(name);
        let Some(factory) = factory.filter(|factory| factory.can_sink_any_caps(&caps)) else {
            continue;
        };
        let Ok(encoder) = factory.create().build() else {
            continue;
        };
        // The plugin can be there without its device or library.
        let opens = encoder.set_state(gst::State::Ready).is_ok();
        let _ = encoder.set_state(gst::State::Null);
        if !opens {
            continue;
        }
        let interval = encoding.whole_after.to_string();
        let kilobits = (encoding.most / 1000).max(1).to_string();
        let finest = encoding.finest.to_string();
        // Its scale of quality: much like the others at three less.
        let factor = encoding.finest.saturating_sub(3).to_string();
        let settings: &[(&str, &str)] = match name {
            "vah264enc" => &[
                ("rate-control", "vbr"),
                ("bitrate", &kilobits),
                ("min-qp", &finest),
                ("key-int-max", &interval),
                ("b-frames", "0"),
            ],
            // Tuned so, it keeps no pictures back: a kill would lose them.
            "x264enc" => &[
                ("tune", "zerolatency"),
                ("speed-preset", "veryfast"),
                ("pass", "qual"),
                ("quantizer", &factor),
                // With this buffer: the most.
                ("bitrate", &kilobits),
                ("vbv-buf-capacity", "2000"),
                ("key-int-max", &interval),
            ],
            _ => &[
                ("usage-type", "screen"),
                ("rate-control", "bitrate"),
                ("bitrate", &encoding.most.to_string()),
                ("qp-min", &finest),
                ("gop-size", &interval),
            ],
        };
        // Only what this version of the plugin has.
        let known = settings
            .iter()
            .filter(|(one, _)| encoder.find_property(one).is_some());
        let settings = known.map(|(property, value)| format!(" {property}={value}"));
        return Ok(settings.fold(name.into(), |all, one| all + &one));
    }
    Err(io::Error::other(
        "No H.264 encoder on this system supports this size.",
    ))
}

/// The best one for H.264.
pub fn decoder() -> Option<gst::ElementFactory> {
    let kind = gst::ElementFactoryType::DECODER | gst::ElementFactoryType::MEDIA_VIDEO;
    let caps = gst::Caps::new_empty_simple("video/x-h264");
    let all = gst::ElementFactory::factories_with_type(kind, gst::Rank::MARGINAL);
    let mut fitting = all.into_iter().filter(|one| one.can_sink_any_caps(&caps));
    let first = fitting.next()?;
    Some(fitting.fold(
        first,
        |best, one| if one.rank() > best.rank() { one } else { best },
    ))
}

struct Track {
    sink: AppSink,
    /// As they are in the file.
    caps: gst::Caps,
}

impl Track {
    /// `None`: that was the last one.
    fn next(&self, pipeline: &Pipeline) -> io::Result<Option<gst::Sample>> {
        loop {
            if let Some(sample) = self.sink.try_pull_sample(ClockTime::from_mseconds(100)) {
                return Ok(Some(sample));
            }
            // A file that breaks off need not have an end.
            if let Some(error) = pipeline.failure() {
                return Err(error);
            }
            if self.sink.is_eos() {
                return Ok(None);
            }
        }
    }
}

struct Source {
    pictures: Track,
    sound: Option<Track>,
    pipeline: Pipeline,
}

impl Source {
    /// Its tracks as they are, or the pictures as I420.
    fn open(file: &Path, decoded: bool, with_sound: bool) -> io::Result<Self> {
        let pipeline = Pipeline::parse("filesrc name=file ! qtdemux name=tracks")?;
        pipeline
            .element::<gst::Element>("file")
            .set_property("location", path(file)?);
        let (found, tracks) = channel();
        let demuxer: gst::Element = pipeline.element("tracks");
        let (all, weak) = (found.clone(), pipeline.0.downgrade());
        demuxer.connect_pad_added(move |_, pad| {
            let pictures = pad.name().starts_with("video");
            if let Some(pipeline) = weak.upgrade()
                && (pictures || with_sound && pad.name().starts_with("audio"))
            {
                let _ = found.send(Some((pictures, sink(&pipeline, pad, pictures && decoded))));
            }
        });
        demuxer.connect_no_more_pads(move |_| {
            let _ = all.send(None);
        });
        pipeline.state(gst::State::Paused)?;

        let (mut pictures, mut sound) = (None, None);
        loop {
            match tracks.recv_timeout(Duration::from_millis(20)) {
                Ok(Some((true, track))) => pictures = Some(track?),
                Ok(Some((false, track))) => sound = Some(track?),
                Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(error) = pipeline.failure() {
                        return Err(error);
                    }
                }
            }
        }
        let pictures = pictures.ok_or_else(|| io::Error::other("The file has no video frames."))?;
        Ok(Self {
            pictures,
            sound,
            pipeline,
        })
    }

    /// From the last whole picture until `at`.
    fn start(&self, at: u64) -> io::Result<()> {
        if at > 0 {
            let how =
                gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_BEFORE;
            let sought = self
                .pipeline
                .0
                .seek_simple(how, ClockTime::from_nseconds(at));
            sought.map_err(|error| self.pipeline.why(error))?;
        }
        self.pipeline.state(gst::State::Playing)
    }
}

fn sink(pipeline: &gst::Pipeline, pad: &gst::Pad, decoded: bool) -> io::Result<Track> {
    let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
    let limit = if pad.name().starts_with("video") {
        QUEUE
    } else {
        0
    };
    let sink = format!("appsink name=sink sync=false async=false max-buffers={limit}");
    let description = if decoded {
        let decoder = decoder().ok_or_else(|| io::Error::other("There is no H.264 decoder."))?;
        let decoder = decoder.name();
        format!("h264parse ! {decoder} ! videoconvert ! video/x-raw,format=I420 ! {sink}")
    } else {
        format!("identity ! {sink}")
    };
    let branch = gst::parse::bin_from_description(&description, true).map_err(io::Error::other)?;
    let sink = branch.by_name("sink").and_then(|sink| sink.downcast().ok());
    let sink = sink.expect("an element of the description");
    let entry = branch.static_pad("sink").expect("a pad for the open end");
    pipeline.add(&branch).map_err(io::Error::other)?;
    branch.sync_state_with_parent().map_err(io::Error::other)?;
    pad.link(&entry).map_err(io::Error::other)?;
    Ok(Track { sink, caps })
}

fn size(caps: &gst::CapsRef) -> io::Result<PixelSize> {
    let side = |name| caps.structure(0)?.get::<i32>(name).ok()?.try_into().ok();
    let size = side("width").zip(side("height"));
    let size = size.map(|(width, height)| PixelSize { width, height });
    size.ok_or_else(|| io::Error::other("The file has no size."))
}

fn time(time: Option<ClockTime>) -> u64 {
    time.map_or(0, ClockTime::nseconds)
}

pub fn index(file: &Path) -> io::Result<Answer> {
    let source = Source::open(file, false, false)?;
    source.start(0)?;
    let (mut times, mut keys, mut end, mut bytes) = (Vec::new(), Vec::new(), 0, 0);
    while let Some(sample) = source.pictures.next(&source.pipeline)? {
        let Some(buffer) = sample.buffer() else {
            continue;
        };
        let at = time(buffer.pts());
        times.push(at);
        if !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT) {
            keys.push(at);
        }
        end = at + time(buffer.duration());
        bytes += buffer.size() as u64;
    }
    times.push(end);
    let bit_rate = (bytes * 8_000_000 / (end / 1000).max(1)).min(u32::MAX.into()) as u32;
    Ok(Answer::Index {
        times,
        keys,
        bit_rate,
    })
}

/// `range` of `from`, the index first. `bit_rate`: the pictures are encoded again, for a player
/// could show what a mark in the file only hides.
pub fn copy(from: &Path, to: &Path, range: Range, bit_rate: Option<u32>) -> io::Result<PixelSize> {
    let source = Source::open(from, bit_rate.is_some(), true)?;
    source.start(range.start)?;
    let Range { start, end } = range;
    // In the new file, unless it is outside.
    let moved = |sample: &gst::Sample| {
        let mut buffer = sample.buffer_owned()?;
        let at = time(buffer.pts());
        let new = buffer.make_mut();
        let until = (at + time(new.duration())).min(end);
        new.set_pts(ClockTime::from_nseconds(at.checked_sub(start)?));
        new.set_dts(
            new.dts()
                .map(|dts| dts.saturating_sub(ClockTime::from_nseconds(start))),
        );
        new.set_duration(ClockTime::from_nseconds(until.saturating_sub(at)));
        (at < end).then_some(buffer)
    };
    let past = |sample: &gst::Sample| {
        let at = sample.buffer().and_then(|buffer| buffer.pts());
        time(at) >= end
    };
    let file_size = size(&source.pictures.caps)?;
    let mut writer = None;
    while let Some(sample) = source.pictures.next(&source.pipeline)? {
        if past(&sample) {
            break;
        }
        let Some(picture) = moved(&sample) else {
            continue;
        };
        let writer = match &mut writer {
            Some(writer) => writer,
            empty => {
                let caps = sample
                    .caps()
                    .ok_or_else(|| io::Error::other("Unsupported video format."))?;
                let pictures = match bit_rate {
                    None => Pictures::Encoded(caps),
                    Some(bit_rate) => {
                        let info = VideoInfo::from_caps(caps).map_err(io::Error::other)?;
                        let rate = info.fps();
                        let frame_rate = rate.numer() as f64 / f64::from(rate.denom().max(1));
                        let frame_rate = (frame_rate.round() as u32).clamp(1, 60);
                        Pictures::Raw {
                            caps,
                            size: file_size,
                            encoding: Encoding::again(file_size, frame_rate, bit_rate),
                        }
                    }
                };
                let sound = source.sound.as_ref().map(|track| &*track.caps);
                empty.insert(Writer::open(to, Layout::IndexFirst, &pictures, sound)?)
            }
        };
        writer.picture(picture)?;
        while let Some(sample) = source.sound.as_ref().and_then(ready) {
            if let Some(sound) = moved(&sample) {
                writer.sound(sound)?;
            }
        }
    }
    let writer =
        writer.ok_or_else(|| io::Error::other("The trimmed range has no video frames."))?;
    if let Some(track) = &source.sound {
        // Else the pictures after the cut would hold the sound up.
        source.pictures.sink.set_drop(true);
        while let Some(sample) = track.next(&source.pipeline)? {
            if past(&sample) {
                break;
            }
            if let Some(sound) = moved(&sample) {
                writer.sound(sound)?;
            }
        }
    }
    writer.finish(to)?;
    Ok(file_size)
}

fn ready(track: &Track) -> Option<gst::Sample> {
    track.sink.try_pull_sample(ClockTime::ZERO)
}

/// Finishes a recording, also one cut by a kill. The old file stays until the new one is complete.
/// `InvalidData`: it has nothing to play.
pub fn whole(file: &Path) -> io::Result<PixelSize> {
    if !drop_cut_fragment(file)? {
        return size(&Source::open(file, false, false)?.pictures.caps);
    }
    let mut temp = file.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = Path::new(&temp);
    if temp.exists() {
        fs::remove_file(temp)?;
    }
    let everything = Range {
        start: 0,
        end: u64::MAX,
    };
    let done = copy(file, temp, everything, None).and_then(|size| {
        fs::rename(temp, file)?;
        Ok(size)
    });
    if done.is_err() {
        // On a full disk its space is needed.
        let _ = fs::remove_file(temp);
    }
    done
}

/// `false`: the file has no fragments, it was finished.
fn drop_cut_fragment(path: &Path) -> io::Result<bool> {
    let mut file = File::options().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    let (mut at, mut end) = (0, 0);
    let (mut movie, mut fragments) = (false, false);
    while at + 16 <= length {
        let mut header = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header)?;
        let size = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            // Up to the end of the file.
            0 => length - at,
            1 => u64::from_be_bytes(header[8..].try_into().unwrap()),
            size => size.into(),
        };
        let next = at.saturating_add(size);
        if size < 8 || next > length {
            break;
        }
        at = next;
        match &header[4..8] {
            b"moov" => movie = true,
            b"moof" => fragments = true,
            b"mdat" => end = at,
            _ => {}
        }
    }
    if !movie || end == 0 {
        return Err(ErrorKind::InvalidData.into());
    }
    if fragments && end < length {
        file.set_len(end)?;
        file.sync_all()?;
    }
    Ok(fragments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kill_costs_only_the_fragment_it_cut_and_an_empty_file_says_so() {
        let file = std::env::temp_dir().join(format!("shot-fragments-{}.mp4", std::process::id()));
        let atom = |tag: &[u8; 4], length: usize| {
            let mut bytes = (length as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(tag);
            bytes.resize(length, 0);
            bytes
        };
        let after = |parts: &[&[u8]]| {
            fs::write(&file, parts.concat()).unwrap();
            let found = drop_cut_fragment(&file).map_err(|error| error.kind());
            (found, fs::metadata(&file).unwrap().len())
        };
        let [start, head, data] =
            [(b"moov", 16), (b"moof", 24), (b"mdat", 32)].map(|(tag, length)| atom(tag, length));
        let cut = after(&[&start, &head, &data, &head, &data[..20]]);
        let finished = after(&[&start, &data]);
        let empty = after(&[&start, &head, &data[..20]]);
        fs::remove_file(&file).unwrap();
        assert_eq!(cut, (Ok(true), 72));
        assert_eq!(finished, (Ok(false), 48));
        assert_eq!(empty.0, Err(ErrorKind::InvalidData));
    }
}
