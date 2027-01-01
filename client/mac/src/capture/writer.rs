use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;

use dispatch2::DispatchQueue;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::NSBitmapImageRep;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSData, NSDate, NSDateFormatter, NSLocale, NSString, ns_string};
use papershot_core::canvas::{Canvas, Image};
use papershot_core::document::Document;
use papershot_core::editor::trim::{Range, Stop};
use papershot_core::geometry::PixelSize;
use papershot_core::history::writer::{self, Change, Shell, Writer};
use papershot_core::history::{Hold, Item, now};
use papershot_core::library::Thumbnail;

use crate::app;
use crate::canvas::{self, cg_image, jpeg, png, render};
use crate::host::Claim;
use crate::{library, trim};

pub type Order = writer::Order<System>;

#[derive(Clone)]
pub struct System;

pub fn resize(image: &Image, size: PixelSize) -> Option<Image> {
    super::pixels(&*cg_image(image)?, size)
}

impl Shell for System {
    type Claim = Claim;
    type Movie = trim::Samples;

    fn decode(&self, file: &[u8]) -> io::Result<(Image, f64)> {
        decode_image(&NSData::with_bytes(file)).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    fn thumbnail(file: &Path, size: PixelSize) -> Thumbnail {
        library::thumbnail(file, size)
    }

    fn encode(&self, image: &Image, scale: f64) -> Option<Vec<u8>> {
        png(&*cg_image(image)?, scale)
    }

    fn density(&self, document: &Document, size: PixelSize, scale: f64) -> f64 {
        document.density(size, scale)
    }

    fn jpeg(image: &Image) -> Option<Vec<u8>> {
        jpeg(&*cg_image(image)?)
    }

    fn render(&self, size: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Option<Image> {
        let image = render(size, |canvas| paint(canvas))?;
        super::pixels(&image, size)
    }

    fn copy(
        &self,
        claim: Claim,
        image: &Image,
        scale: f64,
        png: Arc<Vec<u8>>,
        change: Change,
    ) -> Option<()> {
        let tiff = tiff(image.clone(), scale);
        self.post(move || {
            let copied = tiff.ok_or(()).and_then(|tiff| {
                claim.image_change(&NSData::with_bytes(&png), &NSData::from_vec(tiff))
            });
            match copied {
                Ok(Some(value)) => {
                    let _ = change.set(value);
                }
                Ok(None) => {}
                Err(()) => app::copy_refused(),
            }
        });
        Some(())
    }

    fn recover(&self, recording: &Path) -> io::Result<PixelSize> {
        crate::recorder::file::whole(recording)
    }

    fn open_recording(&self, item: Item, hold: Hold) -> io::Result<trim::Opened> {
        trim::Opened::read(item, hold, trim::video::index)
    }

    fn cut(
        recording: &trim::Opened,
        samples: &trim::Samples,
        to: &Path,
        range: Range,
        stop: &Stop,
    ) -> io::Result<()> {
        autoreleasepool(|_| trim::video::trim(&recording.item.file, to, range, samples, stop))
    }

    fn activity() {
        app::activity();
    }

    fn local_time(&self) -> String {
        local_time()
    }

    fn trash(path: &Path) -> io::Result<()> {
        library::trash(path)
    }

    fn post(&self, act: impl FnOnce() + Send + 'static) {
        DispatchQueue::main().exec_async(act);
    }

    fn fail(&self, what: &'static str, why: String) {
        app::fail(what, why);
    }
}

pub fn start(root: PathBuf, retention_days: u16) -> Sender<Order> {
    let (sender, orders) = mpsc::channel();
    thread::spawn(move || {
        let mut writer = autoreleasepool(|_| Writer::open(System, root, retention_days));
        for order in orders {
            autoreleasepool(|_| writer.run(order));
        }
    });
    sender
}

fn decode_image(data: &NSData) -> Option<(Image, f64)> {
    let bitmap = NSBitmapImageRep::imageRepWithData(data)?;
    let image = bitmap.CGImage()?;
    let size = PixelSize {
        width: CGImage::width(Some(&image)) as u32,
        height: CGImage::height(Some(&image)) as u32,
    };
    let scale = f64::from(size.width) / bitmap.size().width;
    Some((super::pixels(&image, size)?, scale))
}

pub(crate) fn clipboard_tiff(data: &NSData) -> Option<Retained<NSData>> {
    let (image, scale) = decode_image(data)?;
    tiff(image, scale).map(NSData::from_vec)
}

fn tiff(mut image: Image, scale: f64) -> Option<Vec<u8>> {
    if image
        .pixels
        .iter()
        .skip(3)
        .step_by(4)
        .any(|&alpha| alpha < 255)
    {
        for pixel in Arc::make_mut(&mut image.pixels).as_chunks_mut::<4>().0 {
            let white = 255 - pixel[3];
            for channel in &mut pixel[..3] {
                *channel = channel.saturating_add(white);
            }
            pixel[3] = 255;
        }
    }
    canvas::tiff(&*cg_image(&image)?, scale)
}

pub fn local_time() -> String {
    dates("yyyy-MM-dd HH-mm-ss")(now())
}

pub fn dates(format: &str) -> impl Fn(u64) -> String {
    let formatter = NSDateFormatter::new();
    // Without it the calendar and digits are those of the user's region.
    let locale = NSLocale::localeWithLocaleIdentifier(ns_string!("en_US_POSIX"));
    formatter.setLocale(Some(&locale));
    formatter.setDateFormat(Some(&NSString::from_str(format)));
    move |ms| {
        let date = NSDate::dateWithTimeIntervalSince1970(ms as f64 / 1000.0);
        formatter.stringFromDate(&date).to_string()
    }
}

#[cfg(test)]
mod tests;
