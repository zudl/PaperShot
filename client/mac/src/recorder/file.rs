use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_av_foundation::*;
use objc2_core_audio_types::{
    AudioBuffer, AudioStreamBasicDescription, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagsNativeFloatPacked,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionCreate, CMAudioFormatDescriptionGetStreamBasicDescription,
    CMAudioSampleBufferCreateReadyWithPacketDescriptions, CMBlockBuffer, CMClock,
    CMFormatDescription, CMSampleBuffer, CMTime, CMTimeRange, kCMBlockBufferAssureMemoryNowFlag,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString, ns_string};
use papershot_core::canvas::Image;
use papershot_core::geometry::PixelSize;
use papershot_core::gif;
use papershot_core::recorder::{Encoding, GIF_LIMIT, HOLD, Plan, Taken, WHOLE_AFTER};
use papershot_core::settings::{Format, Recording};

use crate::trim::video::url;

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {
    static AVFormatIDKey: Option<&'static NSString>;
    static AVSampleRateKey: Option<&'static NSString>;
    static AVNumberOfChannelsKey: Option<&'static NSString>;
    static AVEncoderBitRateKey: Option<&'static NSString>;
}

/// The most a kill loses, with `HOLD` on top.
const FRAGMENT: f64 = 2.0;
const PATIENCE: Duration = Duration::from_millis(500);
/// Sound can be this late without a gap being filled for it.
const LATE: f64 = 1.0;
/// Silence is written in pieces of at least this.
const SILENCE: f64 = 0.5;
/// A smaller step between two blocks of sound is the drift of two clocks.
const DRIFT: f64 = 0.04;
/// The microphone has to deliver this often, a muted one too. The system sound does not: a silent
/// Mac is normal.
const LOST_SOUND: f64 = 3.0;
/// More than a second of everything: the encoder is too slow for this Mac or this area.
const QUEUE: usize = 256;
/// What is still queued at the end gets this long.
const DRAIN: Duration = Duration::from_secs(1);
const TOO_SLOW: &str = "This Mac could not keep up with the recording.";
/// Until a menu or a dialog that closed is gone from the screen.
const FADE: Duration = Duration::from_millis(300);
const SOUND_RATE: i32 = 48_000;
const NO_PICTURE: &str = "A frame could not be read.";

pub enum Message {
    Screen(Sample),
    Sound(Sample),
    Microphone(Sample),
    Wake,
}

#[derive(Clone)]
struct End {
    at: f64,
    why: Option<String>,
    discard: bool,
}

/// What the stream and the user send to the writer. Never blocks.
#[derive(Clone)]
pub struct Feed {
    messages: SyncSender<Message>,
    /// Beside the queue: a full one does not delay it.
    end: Arc<Mutex<Option<End>>>,
    held: Arc<Mutex<Held>>,
}

pub struct Source {
    messages: Receiver<Message>,
    end: Arc<Mutex<Option<End>>>,
    held: Arc<Mutex<Held>>,
}

/// The user may be ending the recording: the pictures wait.
#[derive(Default)]
struct Held {
    since: Option<f64>,
    over: Option<Instant>,
}

impl Held {
    fn since(&mut self) -> Option<f64> {
        if self.over.is_some_and(|over| over <= Instant::now()) {
            *self = Self::default();
        }
        self.since
    }
}

pub fn queue() -> (Feed, Source) {
    let (sender, messages) = mpsc::sync_channel(QUEUE);
    let end = Arc::new(Mutex::new(None));
    let feed = Feed {
        messages: sender,
        end: end.clone(),
        held: Arc::default(),
    };
    let held = feed.held.clone();
    let source = Source {
        messages,
        end,
        held,
    };
    (feed, source)
}

impl Feed {
    /// Nothing is taken after the end.
    pub fn send(&self, message: Message) {
        if self.end.lock().unwrap().is_some() {
            return;
        }
        if let Err(TrySendError::Full(_)) = self.messages.try_send(message) {
            self.end(Some(TOO_SLOW.into()));
        }
    }

    pub fn end(&self, why: Option<String>) {
        // What the user did not end is kept to the last.
        let held = self.held.lock().unwrap().since();
        let held = held.filter(|_| why.is_none());
        self.set(End {
            at: held.unwrap_or_else(|| seconds(now())),
            why,
            discard: false,
        });
    }

    /// Between `true` and `false` the picture stands still, and an end is one of the beginning.
    pub fn hold(&self, on: bool) {
        let mut held = self.held.lock().unwrap();
        held.since();
        if on {
            held.since.get_or_insert_with(|| seconds(now()));
            held.over = None;
        } else if held.since.is_some() {
            held.over = Some(Instant::now() + FADE);
        }
        drop(held);
        let _ = self.messages.try_send(Message::Wake);
    }

    pub fn discard(&self) {
        self.set(End {
            at: 0.0,
            why: None,
            discard: true,
        });
    }

    fn set(&self, end: End) {
        let mut set = self.end.lock().unwrap();
        // The first reason counts, but a discard always does.
        if set.is_none() || end.discard {
            *set = Some(end);
        }
        drop(set);
        let _ = self.messages.try_send(Message::Wake);
    }
}

pub struct Sample(pub CFRetained<CMSampleBuffer>);

// A sample buffer is immutable once captured, and its reference count is atomic.
unsafe impl Send for Sample {}

pub fn now() -> CMTime {
    unsafe { CMClock::host_time_clock().time() }
}

fn seconds(time: CMTime) -> f64 {
    unsafe { time.seconds() }
}

fn duration(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds)
}

fn time(seconds: f64) -> CMTime {
    unsafe { CMTime::with_seconds(seconds, 1_000_000) }
}

/// Writes until the end. `None`: discarded, or ended before the first frame; then there is no file
/// worth keeping. `started` follows the first frame; `ended` comes at the end, before what is still
/// queued is written.
pub fn take(
    path: &Path,
    plan: &Plan,
    settings: &Recording,
    source: &Source,
    started: impl FnOnce(),
    ended: impl FnOnce(),
) -> Result<Option<Taken>, String> {
    let mut take = Take {
        path,
        plan,
        settings,
        started: Some(started),
        output: None,
        begin: 0.0,
        last: None,
        waiting: None,
    };
    let mut ended = Some(ended);
    let mut draining: Option<Instant> = None;
    let end = loop {
        // It stays set: the source takes nothing more.
        let end = source.end.lock().unwrap().clone();
        if let Some(end) = &end {
            if let Some(ended) = ended.take() {
                ended();
            }
            let since = *draining.get_or_insert_with(Instant::now);
            if end.discard || since.elapsed() > DRAIN {
                break Some(end.clone());
            }
        }
        let waiting = source.messages.try_recv().ok();
        // Only an empty queue shows that the screen is still, and not that this thread is late.
        let still = waiting.is_none();
        if still && draining.is_some() {
            break end;
        }
        let over = source.held.lock().unwrap().over;
        let left = over.map(|over| over.saturating_duration_since(Instant::now()));
        let idle = left.map_or(HOLD, |left| left.min(HOLD));
        let message = match waiting.map_or_else(|| source.messages.recv_timeout(idle), Ok) {
            Ok(message) => message,
            Err(RecvTimeoutError::Timeout) => Message::Wake,
            Err(RecvTimeoutError::Disconnected) => break None,
        };
        let held = source.held.lock().unwrap().since();
        match autoreleasepool(|_| take.step(message, still, end.map(|end| end.at), held)) {
            Ok(None) => {}
            Ok(Some(end)) => break Some(end),
            // What was written before it stays playable.
            Err(why) => {
                break Some(End {
                    at: seconds(now()),
                    why: Some(why),
                    discard: false,
                });
            }
        }
    };
    if let Some(ended) = ended.take() {
        ended();
    }
    let End { at, why, discard } = end.unwrap_or(End {
        at: seconds(now()),
        why: None,
        discard: false,
    });
    let (Some(output), Some((picture, last)), false) = (take.output, take.last, discard) else {
        return why.map_or(Ok(None), Err);
    };
    let failed = output.finish(&picture, at.max(last + 0.001)).err();
    let gif = settings.format == Format::Gif;
    Ok(Some(Taken {
        finished: (gif && failed.is_none()).then_some(plan.size),
        why: why.or(failed),
    }))
}

struct Take<'a, Started> {
    path: &'a Path,
    plan: &'a Plan,
    settings: &'a Recording,
    started: Option<Started>,
    output: Option<Output>,
    begin: f64,
    last: Option<(CFRetained<CVPixelBuffer>, f64)>,
    waiting: Option<CFRetained<CVPixelBuffer>>,
}

impl<Started: FnOnce()> Take<'_, Started> {
    /// `still`: nothing else is queued. `until`: the end, when it is set. `held`: since then
    /// pictures wait.
    fn step(
        &mut self,
        message: Message,
        still: bool,
        until: Option<f64>,
        held: Option<f64>,
    ) -> Result<Option<End>, String> {
        let sample = match &message {
            Message::Screen(sample) | Message::Sound(sample) | Message::Microphone(sample) => {
                Some(sample)
            }
            Message::Wake => None,
        };
        let stamp = sample.map(|sample| seconds(unsafe { sample.0.presentation_time_stamp() }));
        // The timeline is that of the source; without a source, that of the clock.
        let clock = || still.then(|| seconds(now()));
        let Some(time) = stamp.filter(|stamp| stamp.is_finite()).or_else(clock) else {
            return Ok(None);
        };
        // The user may show something private right after the end.
        if until.is_some_and(|until| time >= until) {
            return Ok(None);
        }
        // Before the picture: one from after the limit is not taken.
        if let Some(end) = self.limit(time) {
            return Ok(Some(end));
        }
        match message {
            // Without a picture: the screen has not changed.
            Message::Screen(sample) => {
                if let Some(picture) = unsafe { sample.0.image_buffer() } {
                    if self.output.is_some() && held.is_some_and(|since| time >= since) {
                        self.waiting = Some(picture);
                    } else {
                        self.waiting = None;
                        self.picture(picture, time)?;
                    }
                }
            }
            Message::Sound(sample) => {
                if let Some(Output::Movie(movie)) = &mut self.output {
                    movie.sound(Voice::System, &sample.0)?;
                }
            }
            Message::Microphone(sample) => {
                if let Some(Output::Movie(movie)) = &mut self.output {
                    movie.sound(Voice::Microphone, &sample.0)?;
                }
            }
            Message::Wake => {}
        }
        // A still screen sends no other one.
        if held.is_none()
            && let Some(picture) = self.waiting.take()
        {
            self.picture(picture, time)?;
        }
        if let (Some((picture, at)), Some(output)) = (&mut self.last, &mut self.output) {
            if held.is_none() && time - *at >= HOLD.as_secs_f64() {
                output.picture(picture, time)?;
                *at = time;
            }
            if let Err(missing) = output.advance(time, held)? {
                // Not what the user asked for: nothing of it is kept.
                self.last = None;
                return Err(missing);
            }
        }
        Ok(None)
    }

    fn picture(&mut self, picture: CFRetained<CVPixelBuffer>, mut at: f64) -> Result<(), String> {
        if let Some((_, last)) = &self.last {
            // A repeated frame can be ahead of one that was still on its way.
            at = at.max(last + 0.001);
        }
        if let Some(output) = &mut self.output {
            output.picture(&picture, at)?;
        } else {
            self.begin = at;
            let output = Output::open(self.path, self.plan, self.settings, &picture, at)?;
            self.output = Some(output);
            if let Some(started) = self.started.take() {
                started();
            }
        }
        self.last = Some((picture, at));
        Ok(())
    }

    fn limit(&self, time: f64) -> Option<End> {
        let at = self.begin + GIF_LIMIT.as_secs_f64();
        let over = self.settings.format == Format::Gif && self.output.is_some() && time >= at;
        over.then(|| End {
            at,
            why: Some(format!(
                "GIF recordings are limited to {} seconds.",
                GIF_LIMIT.as_secs()
            )),
            discard: false,
        })
    }
}

enum Output {
    Movie(Movie),
    Gif(Box<gif::Writer>),
}

impl Output {
    fn open(
        path: &Path,
        plan: &Plan,
        settings: &Recording,
        picture: &CVPixelBuffer,
        at: f64,
    ) -> Result<Self, String> {
        match settings.format {
            Format::Mp4 => {
                let movie = Movie::open(path, plan, settings, at)?;
                movie.picture(picture, at)?;
                Ok(Self::Movie(movie))
            }
            Format::Gif => {
                let first = image(picture).ok_or(NO_PICTURE)?;
                gif::Writer::open(path, &first, duration(at), settings.gif_max_width)
                    .map(|gif| Self::Gif(Box::new(gif)))
                    .map_err(|error| error.to_string())
            }
        }
    }

    fn picture(&mut self, picture: &CVPixelBuffer, at: f64) -> Result<(), String> {
        match self {
            Self::Movie(movie) => movie.picture(picture, at),
            Self::Gif(gif) => {
                let picture = image(picture).ok_or(NO_PICTURE)?;
                gif.picture(&picture, duration(at))
                    .map_err(|error| error.to_string())
            }
        }
    }

    /// Puts everything until `at` into the file, whatever came. The inner error: a microphone that
    /// never delivered.
    /// `held`: a GIF cannot be cut back to there later.
    fn advance(&mut self, at: f64, held: Option<f64>) -> Result<Result<(), String>, String> {
        match self {
            Self::Movie(movie) => movie.advance(at),
            Self::Gif(gif) => gif
                .advance(duration(held.map_or(at, |held| held.min(at))))
                .map(Ok)
                .map_err(|error| error.to_string()),
        }
    }

    fn finish(self, picture: &CVPixelBuffer, end: f64) -> Result<(), String> {
        match self {
            Self::Movie(movie) => movie.finish(picture, end),
            Self::Gif(gif) => gif.finish(duration(end)).map_err(|error| error.to_string()),
        }
    }
}

type Settings = Retained<NSDictionary<NSString, AnyObject>>;

fn dictionary(entries: &[(Option<&NSString>, &AnyObject)]) -> Settings {
    let keys: Vec<&NSString> = entries.iter().filter_map(|(key, _)| *key).collect();
    let values: Vec<&AnyObject> = entries.iter().map(|(_, value)| *value).collect();
    NSDictionary::from_slices(&keys, &values)
}

fn number(value: impl Into<f64>) -> Retained<NSNumber> {
    NSNumber::new_f64(value.into())
}

fn sound_settings(channels: i32) -> Settings {
    const AAC: u32 = u32::from_be_bytes(*b"aac ");
    unsafe {
        dictionary(&[
            (AVFormatIDKey, &NSNumber::new_u32(AAC)),
            (AVSampleRateKey, &number(SOUND_RATE)),
            (AVNumberOfChannelsKey, &NSNumber::new_i32(channels)),
            (AVEncoderBitRateKey, &NSNumber::new_i32(80_000 * channels)),
        ])
    }
}

fn pictures_settings(
    writer: &AVAssetWriter,
    size: PixelSize,
    frame_rate: u32,
    encoding: Encoding,
) -> Settings {
    let text = |value: Option<&'static NSString>| value.expect("a constant");
    let whole_after = number(WHOLE_AFTER.as_secs_f64());
    let make = |floor: bool| unsafe {
        let colours = dictionary(&[
            (
                AVVideoColorPrimariesKey,
                text(AVVideoColorPrimaries_ITU_R_709_2),
            ),
            (
                AVVideoTransferFunctionKey,
                text(AVVideoTransferFunction_ITU_R_709_2),
            ),
            (AVVideoYCbCrMatrixKey, text(AVVideoYCbCrMatrix_ITU_R_709_2)),
        ]);
        let (most, rate) = (number(encoding.most), number(frame_rate));
        let (pictures, finest) = (number(encoding.whole_after), number(encoding.finest));
        let in_order = NSNumber::new_bool(false);
        let mut compression: Vec<(_, &AnyObject)> = vec![
            (AVVideoAverageBitRateKey, &most),
            (AVVideoExpectedSourceFrameRateKey, &rate),
            (AVVideoMaxKeyFrameIntervalKey, &pictures),
            (AVVideoMaxKeyFrameIntervalDurationKey, &whole_after),
            (AVVideoAllowFrameReorderingKey, &in_order),
        ];
        if floor {
            compression.push((Some(ns_string!("MinAllowedFrameQP")), &finest));
        }
        let compression = dictionary(&compression);
        dictionary(&[
            (AVVideoCodecKey, text(AVVideoCodecTypeH264)),
            (AVVideoWidthKey, &NSNumber::new_u32(size.width)),
            (AVVideoHeightKey, &NSNumber::new_u32(size.height)),
            (AVVideoColorPropertiesKey, &colours),
            (AVVideoCompressionPropertiesKey, &compression),
        ])
    };
    // An encoder without the floor would end the process with an exception.
    let best = make(true);
    let fits =
        unsafe { writer.canApplyOutputSettings_forMediaType(Some(&best), media(AVMediaTypeVideo)) };
    if fits { best } else { make(false) }
}

fn why(error: Option<Retained<NSError>>) -> String {
    error.map_or("The file could not be written.".into(), |error| {
        error.localizedDescription().to_string()
    })
}

fn media(kind: Option<&'static AVMediaType>) -> &'static AVMediaType {
    kind.expect("a constant of AVFoundation")
}

fn close(writer: &AVAssetWriter) -> Result<(), String> {
    let (done, finished) = mpsc::channel();
    let block = RcBlock::new(move || {
        let _ = done.send(());
    });
    unsafe {
        writer.finishWritingWithCompletionHandler(&block);
        let _ = finished.recv();
        if writer.status() == AVAssetWriterStatus::Completed {
            Ok(())
        } else {
            Err(why(writer.error()))
        }
    }
}

struct Movie {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    pictures: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    tracks: Vec<Track>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Voice {
    System,
    Microphone,
}

/// The encoder puts blocks one after another whatever their times: gaps are filled here.
struct Track {
    voice: Voice,
    input: Retained<AVAssetWriterInput>,
    /// For silence. `None`: nothing came yet.
    format: Option<CFRetained<CMFormatDescription>>,
    until: f64,
    heard: f64,
}

impl Movie {
    fn open(path: &Path, plan: &Plan, settings: &Recording, begin: f64) -> Result<Self, String> {
        unsafe {
            let writer = AVAssetWriter::assetWriterWithURL_fileType_error(
                &url(path),
                AVFileTypeMPEG4.expect("a constant of AVFoundation"),
            )
            .map_err(|error| why(Some(error)))?;
            writer.setMovieFragmentInterval(time(FRAGMENT));

            let video =
                pictures_settings(&writer, plan.size, plan.frame_rate.into(), plan.encoding);
            let input = |kind, settings: &Settings| {
                let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                    media(kind),
                    Some(settings),
                );
                input.setExpectsMediaDataInRealTime(true);
                writer.addInput(&input);
                input
            };
            let video = input(AVMediaTypeVideo, &video);
            let pictures = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(&video, None);
            let voices = [
                (settings.system_sound, Voice::System, 2),
                (settings.microphone.is_some(), Voice::Microphone, 1),
            ];
            let tracks = voices
                .into_iter()
                .filter(|(on, ..)| *on)
                .map(|(_, voice, channels)| Track {
                    voice,
                    input: input(AVMediaTypeAudio, &sound_settings(channels)),
                    format: match voice {
                        Voice::System => system_format(),
                        Voice::Microphone => None,
                    },
                    until: begin,
                    heard: begin,
                })
                .collect();
            if !writer.startWriting() {
                return Err(why(writer.error()));
            }
            writer.startSessionAtSourceTime(time(begin));
            Ok(Self {
                writer,
                video,
                pictures,
                tracks,
            })
        }
    }

    /// `false`: the encoder is behind, and the picture is left out.
    fn picture(&self, picture: &CVPixelBuffer, at: f64) -> Result<(), String> {
        let written = !ready(&self.writer, &self.video)?
            || unsafe {
                self.pictures
                    .appendPixelBuffer_withPresentationTime(picture, time(at))
            };
        written
            .then_some(())
            .ok_or_else(|| why(unsafe { self.writer.error() }))
    }

    fn sound(&mut self, voice: Voice, sample: &CMSampleBuffer) -> Result<(), String> {
        let track = self.tracks.iter_mut().find(|track| track.voice == voice);
        let (Some(track), Some(format)) = (track, unsafe { sample.format_description() }) else {
            return Ok(());
        };
        let at = seconds(unsafe { sample.presentation_time_stamp() });
        let Some(rate) = sound_format(&format).map(|format| format.mSampleRate) else {
            return Ok(());
        };
        track.heard = at;
        // From before the first frame, or already filled.
        if at < track.until - DRIFT {
            return Ok(());
        }
        let mut sample = CFRetained::from(sample);
        if track.voice == Voice::Microphone {
            track.format = Some(format);
        } else if let Some(ours) = &track.format {
            sample = interleaved(&sample, ours).ok_or("The system sound has an unknown format.")?;
        }
        if at > track.until + DRIFT {
            track.silence(&self.writer, at)?;
        }
        track.append(&self.writer, &sample)?;
        track.until += unsafe { sample.num_samples() } as f64 / rate;
        Ok(())
    }

    fn advance(&mut self, at: f64) -> Result<Result<(), String>, String> {
        for track in &mut self.tracks {
            let lost = at - track.heard >= LOST_SOUND;
            if track.format.is_none() {
                if !lost {
                    continue;
                }
                return Ok(Err(
                    "The microphone is not sending audio. Turn it off or choose another.".into(),
                ));
            }
            if lost && track.voice == Voice::Microphone {
                return Err("The microphone stopped.".into());
            }
            if at - track.until > LATE + SILENCE {
                track.silence(&self.writer, at - LATE)?;
            }
        }
        Ok(Ok(()))
    }

    fn finish(self, picture: &CVPixelBuffer, end: f64) -> Result<(), String> {
        // Else the file ends with the last change of the screen.
        self.picture(picture, end - 0.0005)?;
        unsafe {
            let sounds = self.tracks.iter().map(|track| &track.input);
            for input in sounds.chain([&self.video]) {
                input.markAsFinished();
            }
            self.writer.endSessionAtSourceTime(time(end));
        }
        close(&self.writer)
    }
}

/// `false`: the encoder is behind.
fn ready(writer: &AVAssetWriter, input: &AVAssetWriterInput) -> Result<bool, String> {
    let since = Instant::now();
    loop {
        if unsafe { writer.status() } != AVAssetWriterStatus::Writing {
            return Err(why(unsafe { writer.error() }));
        }
        if unsafe { input.isReadyForMoreMediaData() } {
            return Ok(true);
        }
        if since.elapsed() > PATIENCE {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn sound_format(format: &CMFormatDescription) -> Option<AudioStreamBasicDescription> {
    unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(format).as_ref() }.copied()
}

/// Two channels side by side.
fn system_format() -> Option<CFRetained<CMFormatDescription>> {
    let pcm = AudioStreamBasicDescription {
        mSampleRate: SOUND_RATE.into(),
        mFormatID: u32::from_be_bytes(*b"lpcm"),
        mFormatFlags: kAudioFormatFlagsNativeFloatPacked,
        mBytesPerPacket: 8,
        mFramesPerPacket: 1,
        mBytesPerFrame: 8,
        mChannelsPerFrame: 2,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    let mut format = null();
    unsafe {
        CMAudioFormatDescriptionCreate(
            None,
            NonNull::from(&pcm),
            0,
            null(),
            0,
            null(),
            None,
            NonNull::from(&mut format),
        );
        Some(CFRetained::from_raw(NonNull::new(format.cast_mut())?))
    }
}

impl Track {
    fn append(&self, writer: &AVAssetWriter, sample: &CMSampleBuffer) -> Result<(), String> {
        if !ready(writer, &self.input)? {
            return Err(TOO_SLOW.into());
        }
        unsafe { self.input.appendSampleBuffer(sample) }
            .then_some(())
            .ok_or_else(|| why(unsafe { writer.error() }))
    }

    fn silence(&mut self, writer: &AVAssetWriter, to: f64) -> Result<(), String> {
        let Some(format) = &self.format else {
            return Ok(());
        };
        let Some(rate) = sound_format(format).map(|format| format.mSampleRate) else {
            return Ok(());
        };
        let mut left = ((to - self.until) * rate).round() as usize;
        while left > 0 {
            // A second at a time: a long gap must not become one huge block.
            let length = left.min(rate as usize);
            let block =
                silent(format, length, self.until).ok_or("Could not generate audio silence.")?;
            self.append(writer, &block)?;
            self.until += length as f64 / rate;
            left -= length;
        }
        Ok(())
    }
}

fn silent(
    format: &CMFormatDescription,
    length: usize,
    at: f64,
) -> Option<CFRetained<CMSampleBuffer>> {
    let pcm = sound_format(format)?;
    let apart = pcm.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
    let channels = if apart { pcm.mChannelsPerFrame } else { 1 };
    let bytes = length * (pcm.mBytesPerFrame * channels) as usize;
    sound_block(format, &vec![0; bytes], length, at)
}

fn sound_block(
    format: &CMFormatDescription,
    bytes: &[u8],
    length: usize,
    at: f64,
) -> Option<CFRetained<CMSampleBuffer>> {
    let (mut block, mut sample) = (null_mut(), null_mut());
    unsafe {
        CMBlockBuffer::create_with_memory_block(
            None,
            null_mut(),
            bytes.len(),
            None,
            null(),
            0,
            bytes.len(),
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        );
        let block = CFRetained::from_raw(NonNull::new(block)?);
        let from = NonNull::from(bytes).cast();
        CMBlockBuffer::replace_data_bytes(from, &block, 0, bytes.len());
        CMAudioSampleBufferCreateReadyWithPacketDescriptions(
            None,
            &block,
            format,
            length as isize,
            time(at),
            null(),
            NonNull::from(&mut sample),
        );
        Some(CFRetained::from_raw(NonNull::new(sample)?))
    }
}

/// The block in `system_format`: the input fails when the layout changes, and the silence before
/// the first block already has one. `None`: not what the stream was asked for.
fn interleaved(sample: &CMSampleBuffer, format: &CMFormatDescription) -> Option<Interleaved> {
    #[repr(C)]
    struct Channels {
        count: u32,
        buffers: [AudioBuffer; 2],
    }
    let pcm = sound_format(&*unsafe { sample.format_description() }?)?;
    let float = pcm.mFormatFlags & kAudioFormatFlagIsFloat != 0 && pcm.mBitsPerChannel == 32;
    if !float || pcm.mChannelsPerFrame != 2 || pcm.mSampleRate != f64::from(SOUND_RATE) {
        return None;
    }
    if pcm.mFormatFlags & kAudioFormatFlagIsNonInterleaved == 0 {
        return Some(sample.into());
    }
    let length = unsafe { sample.num_samples() } as usize;
    let (mut left, mut right) = (vec![0_f32; length], vec![0_f32; length]);
    let buffer = |channel: &mut Vec<f32>| AudioBuffer {
        mNumberChannels: 1,
        mDataByteSize: (length * 4) as u32,
        mData: channel.as_mut_ptr().cast(),
    };
    let mut channels = Channels {
        count: 2,
        buffers: [buffer(&mut left), buffer(&mut right)],
    };
    // An `AudioBufferList` with two buffers.
    let list = NonNull::from(&mut channels).cast();
    if unsafe { sample.copy_pcm_data_into_audio_buffer_list(0, length as i32, list) } != 0 {
        return None;
    }
    let pairs = left.iter().zip(&right);
    let bytes: Vec<u8> = pairs
        .flat_map(|(left, right)| [left.to_ne_bytes(), right.to_ne_bytes()])
        .flatten()
        .collect();
    let at = seconds(unsafe { sample.presentation_time_stamp() });
    sound_block(format, &bytes, length, at)
}

type Interleaved = CFRetained<CMSampleBuffer>;

impl Drop for Movie {
    fn drop(&mut self) {
        unsafe {
            if self.writer.status() == AVAssetWriterStatus::Writing {
                self.writer.cancelWriting();
            }
        }
    }
}

/// `None`: not BGRA in memory.
fn image(picture: &CVPixelBuffer) -> Option<Image> {
    let size = PixelSize {
        width: CVPixelBufferGetWidth(picture) as u32,
        height: CVPixelBufferGetHeight(picture) as u32,
    };
    let (row, height) = (size.width as usize * 4, size.height as usize);
    let mut pixels = Vec::with_capacity(row * height);
    unsafe {
        if CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return None;
        }
        let (base, stride) = (
            CVPixelBufferGetBaseAddress(picture).cast::<u8>(),
            CVPixelBufferGetBytesPerRow(picture),
        );
        if !base.is_null() && stride >= row {
            for y in 0..height {
                let line = std::slice::from_raw_parts(base.add(y * stride), row);
                pixels.extend_from_slice(line);
            }
        }
        CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags::ReadOnly);
    }
    (!pixels.is_empty()).then(|| Image::new(size, pixels))
}

/// Finishes a recording, also one cut by a kill, and returns its size. The old file stays until the
/// new one is complete. `InvalidData`: it has nothing to play.
pub fn whole(path: &Path) -> io::Result<PixelSize> {
    if path.extension().is_some_and(|kind| kind == "gif") {
        return gif::whole(path);
    }
    if !has_index(path)? {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = Path::new(&temp);
    if temp.exists() {
        fs::remove_file(temp)?;
    }
    let size = autoreleasepool(|_| copy(path, temp, None));
    let done = size.and_then(|size| {
        File::open(temp)?.sync_all()?;
        fs::rename(temp, path)?;
        Ok(size)
    });
    if done.is_err() {
        // On a full disk its space is needed.
        let _ = fs::remove_file(temp);
    }
    done
}

/// Whether the file has an index. Without one there is nothing to play.
fn has_index(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut at = 0;
    while at + 16 <= length {
        let mut header = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header)?;
        if &header[4..8] == b"moov" {
            return Ok(true);
        }
        let short = u32::from_be_bytes(header[..4].try_into().unwrap());
        let size = match short {
            1 => u64::from_be_bytes(header[8..].try_into().unwrap()),
            // Up to the end of the file.
            0 => return Ok(false),
            short => short.into(),
        };
        at = at.saturating_add(size.max(8));
    }
    Ok(false)
}

/// The index comes first, the sound is mixed into one track: players take only the first. The
/// pictures stay as they are, but those of a `part` are encoded again: a player could show what a
/// mark in the file only hides.
#[allow(deprecated)] // Loading without a callback is meant for threads that may wait.
pub fn copy(from: &Path, to: &Path, part: Option<CMTimeRange>) -> io::Result<PixelSize> {
    let failed = |error| io::Error::other(why(error));
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url(from), None);
        let video = asset
            .tracksWithMediaType(media(AVMediaTypeVideo))
            .firstObject()
            .ok_or_else(|| io::Error::other("The file has no video frames."))?;
        let reader = AVAssetReader::assetReaderWithAsset_error(&asset)
            .map_err(|error| failed(Some(error)))?;
        let writer = AVAssetWriter::assetWriterWithURL_fileType_error(
            &url(to),
            AVFileTypeMPEG4.expect("a constant of AVFoundation"),
        )
        .map_err(|error| failed(Some(error)))?;
        writer.setShouldOptimizeForNetworkUse(true);
        let size = video.naturalSize();
        let size = PixelSize {
            width: size.width as u32,
            height: size.height as u32,
        };
        if let Some(part) = part {
            reader.setTimeRange(part);
        }
        let encoded = part.map(|_| {
            // A still recording has few pictures.
            let frame_rate = (video.nominalFrameRate().round() as u32).clamp(30, 60);
            let encoding = Encoding::again(size, frame_rate, video.estimatedDataRate() as u32);
            pictures_settings(&writer, size, frame_rate, encoding)
        });
        const NARROW: u32 = u32::from_be_bytes(*b"420v");
        let decoded = dictionary(&[(
            Some(ns_string!("PixelFormatType")),
            &NSNumber::new_u32(NARROW),
        )]);

        let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
            &video,
            encoded.as_ref().map(|_| &*decoded),
        );
        let format = video.formatDescriptions().firstObject();
        // Bridged from Core Foundation.
        let format = format
            .as_ref()
            .map(|format| &*(&raw const **format).cast::<objc2_core_media::CMFormatDescription>());
        let input =
            AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings_sourceFormatHint(
                media(AVMediaTypeVideo),
                encoded.as_deref(),
                format.filter(|_| encoded.is_none()),
            );
        let output = Retained::into_super(output);
        let mut pairs = vec![(output, input)];

        let sounds = asset.tracksWithMediaType(media(AVMediaTypeAudio));
        if !sounds.is_empty() {
            const PCM: u32 = u32::from_be_bytes(*b"lpcm");
            let plain = dictionary(&[
                (AVFormatIDKey, &NSNumber::new_u32(PCM)),
                (AVSampleRateKey, &number(SOUND_RATE)),
                (AVNumberOfChannelsKey, &NSNumber::new_i32(2)),
            ]);
            let mix =
                AVAssetReaderAudioMixOutput::assetReaderAudioMixOutputWithAudioTracks_audioSettings(
                    &sounds,
                    Some(&plain),
                );
            let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                media(AVMediaTypeAudio),
                Some(&sound_settings(2)),
            );
            pairs.push((Retained::into_super(mix), input));
        }
        for (output, input) in &pairs {
            output.setAlwaysCopiesSampleData(false);
            reader.addOutput(output);
            writer.addInput(input);
        }
        if !reader.startReading() {
            return Err(failed(reader.error()));
        }
        if !writer.startWriting() {
            return Err(failed(writer.error()));
        }
        writer.startSessionAtSourceTime(part.map_or_else(|| time(0.0), |part| part.start));
        while !pairs.is_empty() {
            let mut idle = true;
            let mut refused = false;
            pairs.retain(|(output, input)| {
                while !refused && input.isReadyForMoreMediaData() {
                    idle = false;
                    let sample = output.copyNextSampleBuffer();
                    let Some(sample) = sample else {
                        input.markAsFinished();
                        return false;
                    };
                    refused = !input.appendSampleBuffer(&sample);
                }
                true
            });
            if refused {
                return Err(failed(writer.error()));
            }
            if writer.status() != AVAssetWriterStatus::Writing {
                return Err(failed(writer.error()));
            }
            if idle {
                thread::sleep(Duration::from_millis(1));
            }
        }
        if reader.status() != AVAssetReaderStatus::Completed {
            return Err(failed(reader.error()));
        }
        if let Some(part) = part {
            writer.endSessionAtSourceTime(part.start.add(part.duration));
        }
        close(&writer).map_err(io::Error::other)?;
        Ok(size)
    }
}

#[cfg(test)]
mod tests;
