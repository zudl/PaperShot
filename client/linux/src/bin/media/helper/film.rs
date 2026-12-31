//! Pictures of an MP4, still or playing with its sound.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::ClockTime;
use gstreamer::prelude::*;
use gstreamer_app::{AppSink, AppSinkCallbacks};
use gstreamer_video::prelude::*;
use gstreamer_video::{VideoFrameRef, VideoInfo};
use papershot_core::geometry::PixelSize;
use papershot_linux::media::wire::{Answer, Order};

use super::{Pipeline, path, tell, tell_with};

const EXACTLY: gst::SeekFlags = gst::SeekFlags::FLUSH.union(gst::SeekFlags::ACCURATE);

/// Paused at the first picture; `inside` says how large they are at most.
fn open(file: &Path, inside: PixelSize, sound: bool, sink: &AppSink) -> io::Result<Pipeline> {
    let side = |length: u32| gst::IntRange::new(1, length.clamp(1, i32::MAX as u32) as i32);
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "BGRx")
        .field("width", side(inside.width))
        .field("height", side(inside.height))
        // Without it the proportions could change.
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1));
    sink.set_caps(Some(&caps.build()));
    let player = gst::ElementFactory::make("playbin")
        .property(
            "uri",
            gst::glib::filename_to_uri(path(file)?, None).map_err(io::Error::other)?,
        )
        .property("video-sink", sink)
        .build()
        .map_err(io::Error::other)?;
    player.set_property_from_str("flags", if sound { "video+audio" } else { "video" });
    let player = player
        .downcast()
        .map_err(|_| io::Error::other("No pipeline."))?;
    let player = Pipeline::new(player);
    player.state(gst::State::Paused)?;
    player.wait(gst::MessageType::AsyncDone)?;
    Ok(player)
}

fn send(sample: &gst::Sample, playing: Option<u32>) -> io::Result<()> {
    let unreadable = || io::Error::other("Could not read a video frame.");
    let (buffer, caps) = sample.buffer().zip(sample.caps()).ok_or_else(unreadable)?;
    let info = VideoInfo::from_caps(caps).map_err(io::Error::other)?;
    let frame = VideoFrameRef::from_buffer_ref_readable(buffer, &info).map_err(io::Error::other)?;
    let size = PixelSize {
        width: frame.width(),
        height: frame.height(),
    };
    let row = size.width as usize * 4;
    let mut pixels = Vec::with_capacity(row * size.height as usize);
    let lines = frame.plane_data(0).map_err(io::Error::other)?;
    let stride = frame.plane_stride()[0] as usize;
    for line in lines.chunks(stride).take(size.height as usize) {
        pixels.extend_from_slice(&line[..row]);
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    let at = buffer.pts().map_or(0, ClockTime::nseconds);
    tell_with(&Answer::Picture { size, at, playing }, &pixels);
    Ok(())
}

pub fn pictures(file: &Path, at: &[u64], inside: PixelSize) -> io::Result<()> {
    let sink = AppSink::builder().sync(false).build();
    let player = open(file, inside, false, &sink)?;
    let length = player.0.query_duration::<ClockTime>();
    tell(&Answer::Length(length.map_or(0, ClockTime::nseconds)));
    for &at in at {
        if at > 0 {
            let sought = player.0.seek_simple(EXACTLY, ClockTime::from_nseconds(at));
            sought.map_err(|error| player.why(error))?;
            player.wait(gst::MessageType::AsyncDone)?;
        }
        let sample = sink.pull_preroll().map_err(|error| player.why(error))?;
        send(&sample, None)?;
    }
    Ok(())
}

/// Until `orders` end.
pub fn play(file: &Path, inside: PixelSize, orders: &Receiver<(Instant, Order)>) -> io::Result<()> {
    // Of the order that plays; 0: it stands still.
    let number = Arc::new(AtomicU32::new(0));
    let sink = AppSink::builder().max_buffers(1).drop(true).build();
    let plays = number.clone();
    let shown = |sample: Result<gst::Sample, _>, playing| {
        // Without the application the orders end too.
        let _ = sample
            .map_err(io::Error::other)
            .and_then(|sample: gst::Sample| send(&sample, playing));
        Ok(gst::FlowSuccess::Ok)
    };
    sink.set_callbacks(
        AppSinkCallbacks::builder()
            .new_preroll(move |sink| shown(sink.pull_preroll(), None))
            .new_sample(move |sink| {
                let playing = plays.load(Ordering::Relaxed);
                shown(sink.pull_sample(), (playing > 0).then_some(playing))
            })
            .build(),
    );
    let player = open(file, inside, true, &sink)?;
    let seek = |at, end: Option<u64>| {
        let sought = player.0.seek(
            1.0,
            EXACTLY,
            gst::SeekType::Set,
            ClockTime::from_nseconds(at),
            gst::SeekType::Set,
            end.map(ClockTime::from_nseconds),
        );
        sought.map_err(|error| player.why(error))?;
        player.wait(gst::MessageType::AsyncDone)
    };
    let mut next = None;
    loop {
        let order = match next
            .take()
            .map_or_else(|| orders.recv_timeout(Duration::from_millis(200)), Ok)
        {
            Ok((_, order)) => order,
            Err(RecvTimeoutError::Timeout) => match player.failure() {
                Some(error) => return Err(error),
                None => continue,
            },
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match order {
            Order::Seek(at) => {
                // Under a moving handle only the last one counts.
                next = orders.try_recv().ok();
                if matches!(next, Some((_, Order::Seek(_)))) {
                    continue;
                }
                number.store(0, Ordering::Relaxed);
                player.state(gst::State::Paused)?;
                seek(at, None)?;
            }
            Order::Play(range, at, count) => {
                player.state(gst::State::Paused)?;
                number.store(count, Ordering::Relaxed);
                seek(at, Some(range.end))?;
                player.state(gst::State::Playing)?;
            }
            Order::Pause => {
                number.store(0, Ordering::Relaxed);
                player.state(gst::State::Paused)?;
            }
            Order::Stop | Order::Discard => return Ok(()),
            Order::Hold(_) => {}
        }
    }
}
