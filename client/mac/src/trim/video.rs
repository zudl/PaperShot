use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_av_foundation::{
    AVAssetExportPresetPassthrough, AVAssetExportSession, AVAssetExportSessionStatus,
    AVAssetImageGenerator, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput,
    AVFileTypeMPEG4, AVMediaTypeVideo, AVURLAsset,
};
use objc2_core_foundation::{CFDictionary, CFString, CGSize};
use objc2_core_media::{CMTime, CMTimeRange, kCMSampleAttachmentKey_NotSync};
use objc2_foundation::{NSString, NSURL};
use papershot_core::canvas::Image;
use papershot_core::editor::trim::{Range, SECOND, Stop, THUMBS, Timeline};
use papershot_core::geometry::PixelSize;

use crate::library::pixels;
use crate::recorder::file;

pub struct Sample {
    nanos: u64,
    time: CMTime,
    key: bool,
}

pub fn url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

pub fn nanos(time: CMTime) -> u64 {
    (unsafe { time.seconds() } * SECOND as f64).round() as u64
}

fn time(nanos: u64) -> CMTime {
    unsafe { CMTime::new(nanos as i64, SECOND as i32) }
}

pub fn seek_time(nanos: u64, samples: &[Sample]) -> CMTime {
    sample(nanos, samples).map_or_else(|| time(nanos), |sample| sample.time)
}

fn sample(nanos: u64, samples: &[Sample]) -> Option<&Sample> {
    samples
        .binary_search_by_key(&nanos, |sample| sample.nanos)
        .ok()
        .map(|index| &samples[index])
}

#[allow(deprecated)]
pub fn index(path: &Path) -> io::Result<(Timeline, Arc<[Sample]>)> {
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url(path), None);
        let track = asset
            .tracksWithMediaType(AVMediaTypeVideo.unwrap())
            .firstObject()
            .ok_or_else(|| io::Error::other("The file has no video track."))?;
        let reader = AVAssetReader::assetReaderWithAsset_error(&asset)
            .map_err(|error| io::Error::other(error.localizedDescription().to_string()))?;
        let output =
            AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, None);
        output.setAlwaysCopiesSampleData(false);
        if !reader.canAddOutput(&output) {
            return Err(io::Error::other("Could not read the video track."));
        }
        reader.addOutput(&output);
        if !reader.startReading() {
            return Err(io::Error::other("Could not read the video track."));
        }
        let mut frames = Vec::new();
        while let Some(sample) = autoreleasepool(|_| output.copyNextSampleBuffer()) {
            let time = sample.presentation_time_stamp();
            let non_sync = sample
                .sample_attachments_array(false)
                .is_some_and(|attachments| {
                    attachments.count() != 0
                        && !(&*attachments.value_at_index(0).cast::<CFDictionary>())
                            .value(
                                std::ptr::from_ref::<CFString>(kCMSampleAttachmentKey_NotSync)
                                    .cast(),
                            )
                            .is_null()
                });
            frames.push(Sample {
                nanos: nanos(time),
                time,
                key: !non_sync,
            });
        }
        if reader.status() != AVAssetReaderStatus::Completed {
            return Err(io::Error::other("The video frame index could not be read."));
        }
        let duration = asset.duration();
        let end = nanos(duration);
        frames.retain(|frame| frame.nanos < end);
        frames.sort_by_key(|frame| frame.nanos);
        frames.dedup_by_key(|frame| frame.nanos);
        frames.push(Sample {
            nanos: end,
            time: duration,
            key: false,
        });
        let timeline = Timeline::new(frames.iter().map(|sample| sample.nanos).collect())?;
        Ok((timeline, frames.into()))
    }
}

/// Pictures near those of `Timeline::thumbs`, inside `size`.
#[allow(deprecated)]
pub fn strip(path: &Path, timeline: &Timeline, size: PixelSize) -> Vec<Image> {
    let picture = |generator: &AVAssetImageGenerator, at| {
        let image =
            unsafe { generator.copyCGImageAtTime_actualTime_error(time(at), std::ptr::null_mut()) };
        pixels(&*image.ok()?, size)
    };
    autoreleasepool(|_| unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url(path), None);
        let generator =
            AVAssetImageGenerator::initWithAsset(AVAssetImageGenerator::alloc(), &asset);
        generator.setMaximumSize(CGSize::new(size.width.into(), size.height.into()));
        let Range { start, end } = timeline.range();
        let tolerance = time((end - start) / (2 * THUMBS as u64));
        generator.setRequestedTimeToleranceBefore(tolerance);
        generator.setRequestedTimeToleranceAfter(tolerance);
        let times = timeline.thumbs();
        times.filter_map(|at| picture(&generator, at)).collect()
    })
}

pub fn trim(
    from: &Path,
    to: &Path,
    range: Range,
    samples: &[Sample],
    stop: &Stop,
) -> io::Result<()> {
    let find = |time| {
        sample(time, samples).ok_or_else(|| io::Error::other("The trim is outside the video."))
    };
    let start = find(range.start)?;
    let end = find(range.end)?;
    let range = CMTimeRange {
        start: start.time,
        duration: unsafe { end.time.subtract(start.time) },
    };
    if start.key {
        pass(from, to, range, stop)
    } else {
        autoreleasepool(|_| file::copy(from, to, Some((range, stop))).map(drop))
    }
}

/// The samples as they are.
#[allow(deprecated)]
fn pass(from: &Path, to: &Path, range: CMTimeRange, stop: &Stop) -> io::Result<()> {
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url(from), None);
        let session = AVAssetExportSession::exportSessionWithAsset_presetName(
            &asset,
            AVAssetExportPresetPassthrough,
        )
        .ok_or_else(|| io::Error::other("This recording cannot be exported."))?;
        session.setTimeRange(range);
        session.setShouldOptimizeForNetworkUse(true);
        session.setOutputURL(Some(&url(to)));
        session.setOutputFileType(AVFileTypeMPEG4);
        let (done, finished) = mpsc::channel();
        let completion = RcBlock::new(move || {
            let _ = done.send(());
        });
        session.exportAsynchronouslyWithCompletionHandler(&completion);
        while let Err(ended) = finished.recv_timeout(Duration::from_millis(50)) {
            if ended == RecvTimeoutError::Disconnected {
                return Err(io::Error::other(ended));
            }
            if stop.is_asked() {
                session.cancelExport();
            }
        }
        if session.status() == AVAssetExportSessionStatus::Completed {
            Ok(())
        } else {
            Err(io::Error::other(session.error().map_or_else(
                || "The recording could not be exported.".into(),
                |error| error.localizedDescription().to_string(),
            )))
        }
    }
}
