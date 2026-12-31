use std::ffi::c_void;
use std::ops::Range;
use std::path::PathBuf;
use std::ptr::{NonNull, null, null_mut};
use std::thread;

use objc2_core_media::CMSampleTimingInfo;
use objc2_core_video::{CVPixelBufferCreate, kCVPixelFormatType_32BGRA};
use objc2_foundation::ns_string;
use papershot_core::editor::trim::THUMBS;
use papershot_core::geometry::PixelRect;
use papershot_core::gif;

use super::*;
use crate::trim::video;

#[repr(C)]
struct Pcm {
    rate: f64,
    format: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMAudioFormatDescriptionCreate(
        allocator: *const c_void,
        format: *const Pcm,
        layout_size: usize,
        layout: *const c_void,
        cookie_size: usize,
        cookie: *const c_void,
        extensions: *const c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn CMVideoFormatDescriptionCreateForImageBuffer(
        allocator: *const c_void,
        image: *const CVPixelBuffer,
        out: *mut *mut c_void,
    ) -> i32;
    fn CMSampleBufferCreateReadyWithImageBuffer(
        allocator: *const c_void,
        image: *const CVPixelBuffer,
        format: *mut c_void,
        timing: *const CMSampleTimingInfo,
        out: *mut *mut CMSampleBuffer,
    ) -> i32;
    fn CMBlockBufferCreateWithMemoryBlock(
        allocator: *const c_void,
        memory: *mut c_void,
        length: usize,
        block_allocator: *const c_void,
        source: *const c_void,
        offset: usize,
        data_length: usize,
        flags: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn CMBlockBufferReplaceDataBytes(
        bytes: *const c_void,
        block: *mut c_void,
        offset: usize,
        length: usize,
    ) -> i32;
    fn CMAudioSampleBufferCreateReadyWithPacketDescriptions(
        allocator: *const c_void,
        block: *mut c_void,
        format: *mut c_void,
        samples: isize,
        at: CMTime,
        packets: *const c_void,
        out: *mut *mut CMSampleBuffer,
    ) -> i32;
    fn CFRelease(object: *mut c_void);
}

unsafe fn owned(sample: *mut CMSampleBuffer) -> Sample {
    Sample(unsafe { CFRetained::from_raw(NonNull::new(sample).unwrap()) })
}

/// Grey with a bar that moves by a pixel per frame; white where the sound is.
fn picture(size: PixelSize, index: u32, white: bool, at: f64) -> Sample {
    let (width, height) = (size.width as usize, size.height as usize);
    unsafe {
        let mut buffer = null_mut();
        let created = CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            None,
            NonNull::from(&mut buffer),
        );
        assert_eq!(created, 0);
        let buffer = CFRetained::from_raw(NonNull::new(buffer).unwrap());
        CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        let base = CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
        let bar = index as usize % width;
        for y in 0..height {
            let row = std::slice::from_raw_parts_mut(base.add(y * stride), width * 4);
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let near = (bar..bar + 16).contains(&x);
                let shade = if white { 255 } else { 90 };
                *pixel = [if near { 200 } else { shade }, shade, shade, 255];
            }
        }
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        let mut format = null_mut();
        CMVideoFormatDescriptionCreateForImageBuffer(null(), &*buffer, &mut format);
        let timing = CMSampleTimingInfo {
            duration: time(1.0 / 60.0),
            presentationTimeStamp: time(at),
            decodeTimeStamp: objc2_core_media::kCMTimeInvalid,
        };
        let mut sample = null_mut();
        CMSampleBufferCreateReadyWithImageBuffer(null(), &*buffer, format, &timing, &mut sample);
        CFRelease(format);
        owned(sample)
    }
}

/// The channels one after another, as the system sends its sound; one channel has no layout.
fn sound(rate: u32, channels: u32, length: usize, at: f64, wave: impl Fn(usize) -> f32) -> Sample {
    laid_out(true, rate, channels, length, at, wave)
}

/// 32-bit float PCM, `wave` gives the value at a second since the start.
fn laid_out(
    apart: bool,
    rate: u32,
    channels: u32,
    length: usize,
    at: f64,
    wave: impl Fn(usize) -> f32,
) -> Sample {
    let count = channels as usize;
    let samples: Vec<f32> = if apart {
        (0..length * count)
            .map(|index| wave(index % length))
            .collect()
    } else {
        (0..length * count)
            .map(|index| wave(index / count))
            .collect()
    };
    let frame = if apart { 4 } else { 4 * channels };
    let bytes = samples.len() * 4;
    let format = Pcm {
        rate: rate.into(),
        format: u32::from_be_bytes(*b"lpcm"),
        flags: 1 | 8 | if apart { 32 } else { 0 },
        bytes_per_packet: frame,
        frames_per_packet: 1,
        bytes_per_frame: frame,
        channels,
        bits: 32,
        reserved: 0,
    };
    unsafe {
        let (mut description, mut block, mut sample) = (null_mut(), null_mut(), null_mut());
        assert_eq!(
            CMAudioFormatDescriptionCreate(
                null(),
                &format,
                0,
                null(),
                0,
                null(),
                null(),
                &mut description
            ),
            0
        );
        const NOW: u32 = 1;
        CMBlockBufferCreateWithMemoryBlock(
            null(),
            null_mut(),
            bytes,
            null(),
            null(),
            0,
            bytes,
            NOW,
            &mut block,
        );
        CMBlockBufferReplaceDataBytes(samples.as_ptr().cast(), block, 0, bytes);
        CMAudioSampleBufferCreateReadyWithPacketDescriptions(
            null(),
            block,
            description,
            length as isize,
            time(at),
            null(),
            &mut sample,
        );
        CFRelease(block);
        CFRelease(description);
        owned(sample)
    }
}

const TICK: usize = 960;

#[derive(Default)]
struct Script {
    length: f64,
    still: Range<f64>,
    idle: bool,
    mute: Range<f64>,
    unplugged: Option<f64>,
    side_by_side: bool,
    /// No end: as at a kill.
    open: bool,
}

/// Every second begins with 0.1 s of white and of a tone.
fn play(feed: &Feed, plan: &Plan, settings: &Recording, script: &Script) {
    let begin = seconds(now()) + 0.05;
    let rate = f64::from(plan.frame_rate);
    let (mut frame, mut block) = (0_u32, 0_usize);
    loop {
        let (screen, heard) = (f64::from(frame) / rate, (block * TICK) as f64 / 48_000.0);
        let at = screen.min(heard);
        if at >= script.length {
            break;
        }
        let sent = autoreleasepool(|_| {
            if screen <= heard {
                frame += 1;
                let sample = if !script.still.contains(&screen) {
                    let white = screen % 1.0 < 0.0999;
                    picture(plan.size, frame, white, begin + screen)
                } else if script.idle {
                    sound(48_000, 1, 1, begin + screen, |_| 0.0)
                } else {
                    return Ok(());
                };
                return feed.messages.send(Message::Screen(sample));
            }
            let tone = |hertz: f32| {
                move |index: usize| {
                    let index = block * TICK + index;
                    let phase = index as f32 / 48_000.0 * hertz * std::f32::consts::TAU;
                    if index % 48_000 < 4_800 {
                        phase.sin() * 0.4
                    } else {
                        0.0
                    }
                }
            };
            if settings.system_sound && !script.mute.contains(&heard) {
                let sample = laid_out(
                    !script.side_by_side,
                    48_000,
                    2,
                    TICK,
                    begin + heard,
                    tone(1_000.0),
                );
                feed.messages.send(Message::Sound(sample))?;
            }
            let lost = script.unplugged.is_some_and(|at| heard >= at);
            if settings.microphone.is_some() && !lost {
                let sample = sound(48_000, 1, TICK, begin + heard, tone(3_000.0));
                feed.messages.send(Message::Microphone(sample))?;
            }
            block += 1;
            Ok(())
        });
        if sent.is_err() {
            return;
        }
    }
    if !script.open {
        feed.set(End {
            at: begin + script.length,
            why: None,
            discard: false,
        });
    }
}

fn plan(width: u32, height: u32, settings: &Recording) -> Plan {
    let area = PixelRect {
        x: 0,
        y: 0,
        width,
        height,
    };
    Plan::new(area, 2.0, settings)
}

fn attempt(
    path: &Path,
    plan: &Plan,
    settings: &Recording,
    script: &Script,
) -> Result<Option<Taken>, String> {
    let (feed, source) = queue();
    thread::scope(|scope| {
        scope.spawn(move || play(&feed, plan, settings, script));
        let taken = take(path, plan, settings, &source, || {}, || {});
        // The player must not wait for a reader that has ended.
        drop(source);
        taken
    })
}

fn record(path: &Path, plan: &Plan, settings: &Recording, script: &Script) -> Taken {
    attempt(path, plan, settings, script).unwrap().unwrap()
}

#[test]
fn a_kill_keeps_the_video_when_screen_and_sound_stop_changing() {
    let directory = Directory::new("killed");
    let path = directory.0.join("recording.mp4");
    let copy = directory.0.join("killed.mp4");
    let settings = Recording {
        system_sound: true,
        microphone: Some("synthetic".into()),
        ..Recording::default()
    };
    let script = Script {
        length: 9.0,
        open: true,
        still: 0.5..9.0,
        idle: true,
        mute: 1.0..9.0,
        ..Script::default()
    };
    let plan = plan(320, 240, &settings);
    let (feed, source) = queue();
    let left = thread::scope(|scope| {
        let (path, plan, settings) = (&path, &plan, &settings);
        scope.spawn(move || take(path, plan, settings, &source, || {}, || {}));
        // Dropped by a failed check too: it ends the writer.
        let feed = feed;
        play(&feed, plan, settings, &script);
        let since = Instant::now();
        let mut length = 0;
        let mut left = 0.0;
        loop {
            let current = fs::metadata(path).map_or(0, |meta| meta.len());
            if current > length && fs::copy(path, &copy).is_ok() {
                length = current;
                if whole(&copy).is_ok() {
                    left = length_and_sounds(&copy).0;
                }
            }
            if left >= 5.0 || since.elapsed() > Duration::from_secs(3) {
                feed.discard();
                return left;
            }
            thread::yield_now();
        }
    });
    assert!((5.0..9.1).contains(&left), "{left} of 9 s");
}

#[allow(deprecated)]
fn tones(path: &Path) -> Vec<f64> {
    let mut starts = Vec::new();
    let (mut index, mut quiet) = (0_usize, usize::MAX);
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url(path), None);
        let track = asset.tracksWithMediaType(media(AVMediaTypeAudio));
        let reader = AVAssetReader::assetReaderWithAsset_error(&asset).unwrap();
        const PCM: u32 = u32::from_be_bytes(*b"lpcm");
        let plain = dictionary(&[
            (AVFormatIDKey, &NSNumber::new_u32(PCM)),
            (AVSampleRateKey, &number(SOUND_RATE)),
            (AVNumberOfChannelsKey, &NSNumber::new_i32(1)),
            (
                Some(ns_string!("AVLinearPCMBitDepthKey")),
                &NSNumber::new_i32(16),
            ),
            (
                Some(ns_string!("AVLinearPCMIsFloatKey")),
                &NSNumber::new_bool(false),
            ),
        ]);
        let output =
            AVAssetReaderAudioMixOutput::assetReaderAudioMixOutputWithAudioTracks_audioSettings(
                &track,
                Some(&plain),
            );
        reader.addOutput(&output);
        assert!(reader.startReading());
        while let Some(sample) = output.copyNextSampleBuffer() {
            let block = sample.data_buffer().unwrap();
            let mut bytes = vec![0_u8; block.data_length()];
            let to = NonNull::new(bytes.as_mut_ptr()).unwrap().cast();
            block.copy_data_bytes(0, bytes.len(), to);
            for value in bytes.as_chunks::<2>().0 {
                if i16::from_le_bytes(*value).unsigned_abs() > 1_000 {
                    if quiet > 4_800 {
                        starts.push(index as f64 / f64::from(SOUND_RATE));
                    }
                    quiet = 0;
                } else {
                    quiet = quiet.saturating_add(1);
                }
                index += 1;
            }
        }
    }
    starts
}

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> Self {
        let name = format!("shot-recorder-{test}-{}", std::process::id());
        let directory = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir(&directory).unwrap();
        Self(directory)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn boxes(path: &Path) -> Vec<String> {
    let bytes = fs::read(path).unwrap();
    let (mut at, mut names) = (0, Vec::new());
    while at + 8 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        names.push(String::from_utf8_lossy(&bytes[at + 4..at + 8]).into_owned());
        let long = || u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()) as usize;
        at += if length == 1 { long() } else { length.max(8) };
    }
    names
}

/// Seconds, and the number of sound tracks.
#[allow(deprecated)]
fn length_and_sounds(path: &Path) -> (f64, usize) {
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url(path), None);
        let sounds = asset.tracksWithMediaType(media(AVMediaTypeAudio));
        (seconds(asset.duration()), sounds.len())
    }
}

fn gif_delays(path: &Path) -> (u32, bool) {
    let bytes = fs::read(path).unwrap();
    // Graphic control extensions: 21 F9 04 flags delay delay index 00.
    let delays = bytes
        .windows(8)
        .filter(|w| w[..3] == [0x21, 0xF9, 4] && w[7] == 0)
        .map(|w| u32::from(u16::from_le_bytes([w[4], w[5]])));
    (delays.sum(), bytes.last() == Some(&0x3B))
}

#[test]
fn a_recording_has_its_index_first_one_mixed_sound_track_and_its_full_length() {
    let directory = Directory::new("whole");
    let path = directory.0.join("a.mp4");
    let settings = Recording {
        system_sound: true,
        microphone: Some("synthetic".into()),
        ..Recording::default()
    };
    let plan = plan(321, 241, &settings);
    let script = Script {
        length: 5.0,
        still: 1.0..9.0,
        ..Script::default()
    };
    let taken = record(&path, &plan, &settings, &script);
    assert_eq!(taken.why, None);
    assert_eq!(whole(&path).unwrap(), plan.size);
    let boxes = boxes(&path);
    let place = |name: &str| boxes.iter().position(|one| one == name);
    assert!(
        place("moov") < place("mdat") && place("moof").is_none(),
        "{boxes:?}"
    );
    let (length, sounds) = length_and_sounds(&path);
    assert!((length - 5.0).abs() < 0.1, "{length}");
    assert_eq!(sounds, 1);
}

#[test]
fn a_cut_between_whole_pictures_has_nothing_from_before_it_and_keeps_its_sound_in_place() {
    let directory = Directory::new("cut");
    let [path, cut] = ["recording.mp4", "cut.mp4"].map(|name| directory.0.join(name));
    let settings = Recording {
        system_sound: true,
        ..Recording::default()
    };
    let script = Script {
        length: 4.0,
        ..Script::default()
    };
    record(&path, &plan(320, 240, &settings), &settings, &script);
    whole(&path).unwrap();
    let (timeline, samples) = video::index(&path).unwrap();
    let start = timeline.thumbs().find(|at| *at > 1_300_000_000).unwrap();
    let end = timeline.range().end;
    let range = papershot_core::editor::trim::Range { start, end };
    video::trim(&path, &cut, range, &samples).unwrap();
    let (first, _) = video::index(&cut).unwrap();
    assert_eq!(first.range().start, 0);
    let left = (end - start) as f64 / 1e9;
    assert!((first.range().end as f64 / 1e9 - left).abs() < 0.02);
    let pictures = |timeline: &papershot_core::editor::trim::Timeline, from| {
        let last = timeline.range().end - 1;
        timeline.frame_at(last) - timeline.frame_at(from)
    };
    assert_eq!(pictures(&first, 0), pictures(&timeline, start));
    let begins = start as f64 / 1e9;
    let expected: Vec<f64> = tones(&path).iter().map(|at| at - begins).collect();
    let expected: Vec<f64> = expected.into_iter().filter(|at| *at > 0.0).collect();
    let heard = tones(&cut);
    assert_eq!(heard.len(), expected.len(), "{heard:?} {expected:?}");
    for (heard, expected) in heard.iter().zip(expected) {
        assert!((heard - expected).abs() < DRIFT, "{heard} {expected}");
    }
}

#[test]
fn nothing_from_after_the_end_gets_into_the_file() {
    let directory = Directory::new("after");
    for format in [Format::Mp4, Format::Gif] {
        let path = directory.0.join(match format {
            Format::Mp4 => "a.mp4",
            Format::Gif => "a.gif",
        });
        let settings = Recording {
            format,
            ..Recording::default()
        };
        let plan = plan(40, 30, &settings);
        let shown = |white, at| Message::Screen(picture(plan.size, 0, white, at));
        let begin = seconds(now()) - 5.0;
        let end = |at| End {
            at,
            why: None,
            discard: false,
        };
        let (feed, source) = queue();
        feed.send(shown(false, begin));
        feed.set(end(begin + 0.5));
        feed.send(shown(true, begin + 0.3));
        feed.messages.send(shown(true, begin + 0.9)).unwrap();
        let taken = take(&path, &plan, &settings, &source, || {}, || {});
        assert!(taken.unwrap().is_some());
        let strip = if format == Format::Mp4 {
            let (timeline, _) = video::index(&path).unwrap();
            video::strip(&path, &timeline, plan.size)
        } else {
            let timeline = gif::timeline(&path).unwrap();
            gif::strip(&path, &timeline, |image| Some(image.clone())).unwrap()
        };
        assert_eq!(strip.len(), THUMBS);
        let dark = |image: &Image| image.pixels[20 * 4] < 120;
        assert!(strip.iter().all(dark), "a white picture");
        whole(&path).unwrap();
        let length = match format {
            Format::Mp4 => length_and_sounds(&path).0,
            Format::Gif => f64::from(gif_delays(&path).0) / 100.0,
        };
        assert!((length - 0.5).abs() < 0.03, "{length}");

        fs::remove_file(&path).unwrap();
        let (feed, source) = queue();
        feed.set(end(begin));
        feed.messages.send(shown(true, begin + 0.1)).unwrap();
        let taken = take(&path, &plan, &settings, &source, || {}, || {});
        assert!(taken.unwrap().is_none() && !path.exists());
    }
}

/// Pressed Stop, an open menu or question: the picture has none of it when the recording ends there.
#[test]
fn what_is_seen_while_the_user_ends_it_is_kept_only_if_it_goes_on() {
    let directory = Directory::new("held");
    let try_one = &|format, goes_on: bool, why: Option<String>| {
        let settings = Recording {
            format,
            system_sound: true,
            ..Recording::default()
        };
        let plan = plan(40, 30, &settings);
        let kind = if format == Format::Gif { "gif" } else { "mp4" };
        let name = format!("{goes_on}-{}.{kind}", why.is_some());
        let path = directory.0.join(name);
        let (feed, source) = queue();
        let shown = |white| Message::Screen(picture(plan.size, 0, white, seconds(now())));
        let user = why.is_none();
        let taken = thread::scope(|scope| {
            // The receiver stays on one thread.
            let source = source;
            let writing = scope.spawn(|| take(&path, &plan, &settings, &{ source }, || {}, || {}));
            let begin = seconds(now());
            feed.send(Message::Screen(picture(plan.size, 0, false, begin)));
            thread::sleep(Duration::from_millis(400));
            feed.hold(true);
            let held = feed.held.lock().unwrap().since.unwrap();
            thread::sleep(Duration::from_millis(50));
            feed.send(shown(true));
            thread::sleep(HOLD + Duration::from_millis(400));
            if goes_on {
                feed.hold(false);
                thread::sleep(FADE + Duration::from_secs(1));
            }
            feed.end(why);
            let end = if user && !goes_on {
                held
            } else {
                seconds(now())
            };
            (writing.join().unwrap(), end - begin)
        });
        let (taken, expected) = taken;
        assert!(taken.unwrap().is_some());
        whole(&path).unwrap();
        let length = if format == Format::Gif {
            let mut file = gif::Preview::open(&path).unwrap();
            let mut frames = (0..).map_while(|frame| file.picture(frame).ok());
            let white = |image: &Image| image.pixels[20 * 4] > 200;
            assert_eq!(frames.any(|frame| white(&frame)), goes_on);
            f64::from(gif_delays(&path).0) / 100.0
        } else {
            length_and_sounds(&path).0
        };
        assert!(
            (length - expected).abs() < 0.05,
            "{format:?} {length} of {expected}"
        );
    };
    thread::scope(|scope| {
        for format in [Format::Mp4, Format::Gif] {
            scope.spawn(move || try_one(format, false, None));
            scope.spawn(move || try_one(format, true, None));
            scope.spawn(move || try_one(format, false, Some("lost".into())));
        }
    });
}

/// The first blocks come after silence of another layout.
#[test]
fn a_microphone_lost_on_the_way_ends_the_recording_and_keeps_the_file() {
    let directory = Directory::new("lost");
    let path = directory.0.join("a.mp4");
    let settings = Recording {
        microphone: Some("synthetic".into()),
        ..Recording::default()
    };
    let script = Script {
        length: 8.0,
        unplugged: Some(2.0),
        ..Script::default()
    };
    let taken = record(&path, &plan(320, 240, &settings), &settings, &script);
    assert!(taken.why.is_some_and(|why| why.contains("microphone")));
    whole(&path).unwrap();
    let (length, _) = length_and_sounds(&path);
    assert!((4.5..7.9).contains(&length), "{length}");
}

#[test]
fn a_silent_mac_is_recorded_and_its_first_sound_keeps_its_place() {
    let directory = Directory::new("silent");
    let path = directory.0.join("a.mp4");
    let settings = Recording {
        system_sound: true,
        ..Recording::default()
    };
    let plan = plan(320, 240, &settings);
    for (mute, side_by_side, expected) in
        [(0.0..9.0, false, vec![]), (0.0..4.5, true, vec![5.0, 6.0])]
    {
        let script = Script {
            length: 7.0,
            mute,
            side_by_side,
            ..Script::default()
        };
        let taken = record(&path, &plan, &settings, &script);
        assert_eq!(taken.why, None);
        whole(&path).unwrap();
        let (length, sounds) = length_and_sounds(&path);
        assert!(
            (length - 7.0).abs() < 0.1 && sounds == 1,
            "{length} {sounds}"
        );
        let tones = tones(&path);
        assert_eq!(tones.len(), expected.len(), "{tones:?}");
        for (tone, expected) in tones.iter().zip(expected) {
            assert!((tone - expected).abs() < 0.05, "{tones:?}");
        }
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn a_full_queue_ends_the_recording_and_keeps_what_was_queued() {
    let directory = Directory::new("full");
    let path = directory.0.join("a.gif");
    let settings = Recording {
        format: Format::Gif,
        ..Recording::default()
    };
    let plan = plan(40, 30, &settings);
    let (feed, source) = queue();
    let begin = seconds(now()) - 60.0;
    for index in 0..QUEUE as u32 + 9 {
        let at = begin + f64::from(index) / 15.0;
        feed.send(Message::Screen(picture(plan.size, index, false, at)));
    }
    feed.end(None);
    let taken = take(&path, &plan, &settings, &source, || {}, || {});
    assert_eq!(taken.unwrap().unwrap().why.as_deref(), Some(TOO_SLOW));
    whole(&path).unwrap();
    assert!(gif_delays(&path).0 >= 1_700);
}

#[test]
fn an_unplayable_file_is_left_as_it_is() {
    let directory = Directory::new("unplayable");
    for (name, bytes) in [
        ("a.mp4", &b"\0\0\0\x18ftypmp42"[..]),
        ("a.gif", b"GIF89a\x28\0\x1E\0\0\0\0\x2C"),
    ] {
        let path = directory.0.join(name);
        fs::write(&path, bytes).unwrap();
        assert!(whole(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 2);
}

#[test]
fn a_gif_keeps_its_timing_ends_at_the_limit_and_is_whole_after_a_kill() {
    let directory = Directory::new("gif");
    let path = directory.0.join("a.gif");
    let settings = Recording {
        format: Format::Gif,
        gif_frame_rate: 7,
        ..Recording::default()
    };
    let plan = plan(40, 30, &settings);
    let script = |length, still| Script {
        length,
        still,
        ..Script::default()
    };
    let taken = record(&path, &plan, &settings, &script(3.0, 1.0..2.0));
    assert_eq!(taken.why, None);
    assert_eq!(gif_delays(&path), (300, true));

    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    assert_eq!(whole(&path).unwrap(), plan.size);
    assert_eq!(fs::read(&path).unwrap(), bytes);

    fs::remove_file(&path).unwrap();
    let taken = record(&path, &plan, &settings, &script(70.0, 0.0..0.0));
    assert!(taken.why.is_some());
    assert_eq!(gif_delays(&path), (6_000, true));
}
