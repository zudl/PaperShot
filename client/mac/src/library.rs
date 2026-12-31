use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::rc::Rc;
use std::{fs, io};

use objc2::rc::autoreleasepool;
use objc2::{AnyThread, MainThreadMarker};
use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFString, CFType, CFURL, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBlendMode, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_core_media::kCMTimeZero;
use objc2_foundation::NSFileManager;
use objc2_image_io::{
    CGImageSource, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceThumbnailMaxPixelSize,
};
use papershot_core::canvas::Image;
use papershot_core::cloud::List;
use papershot_core::geometry::PixelSize;
use papershot_core::gif;
use papershot_core::history::{History, now};
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::library::{self, Command, Entry, Library, Thumbnail, duration};

use crate::capture::writer::dates;
use crate::editor;
use crate::host::{Host, Kind};

pub fn open(
    mtm: MainThreadMarker,
    keys: Rc<Keymap>,
    command: impl Fn(Command) + 'static,
    closed: impl Fn() + 'static,
) -> Host<Library> {
    let frame = editor::centred(mtm, Library::SIZE, |_, room| Library::fit(room));
    let host = Host::open(
        mtm,
        Kind::Window { title: "Library" },
        frame,
        Library::new(Platform::Mac, keys),
        move |_, asked| command(asked),
        closed,
    );
    if let Some(window) = host.window() {
        window.setContentMinSize(editor::ns_size(Library::SMALLEST));
    }
    host
}

pub fn entries(history: &History, list: &List) -> Vec<Entry> {
    let (day, time) = (dates("EEE, MMM d, yyyy"), dates("HH:mm"));
    let short = dates("MMM d");
    self::library::entries(history, list, now(), |ms| (day(ms), time(ms)), short)
}

pub fn trash(path: &Path) -> io::Result<()> {
    let url = if path.is_dir() {
        CFURL::from_directory_path(path)
    } else {
        CFURL::from_file_path(path)
    };
    let url = url.ok_or(io::ErrorKind::InvalidInput)?;
    autoreleasepool(|_| {
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(url.as_ref(), None)
            .map_err(|error| io::Error::other(error.localizedDescription().to_string()))
    })
}

pub fn publish(temp: &Path, to: &Path) -> io::Result<()> {
    let [old, new] = [temp, to].map(|path| CString::new(path.as_os_str().as_bytes()));
    let (old, new) = (old?, new?);
    if unsafe { libc::renamex_np(old.as_ptr(), new.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::ENOTSUP) {
        return Err(error);
    }
    // exFAT, FAT32: a file that comes in this moment is lost.
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(temp, to),
        Err(error) => Err(error),
    }
}

pub fn thumbnail(path: &Path, size: PixelSize) -> Thumbnail {
    autoreleasepool(|_| decode(path, size))
}

fn decode(path: &Path, size: PixelSize) -> Thumbnail {
    if path.extension().is_some_and(|ext| ext == "mp4") {
        return video_thumbnail(path, size);
    }
    let mut thumbnail = Thumbnail {
        image: None,
        duration: None,
    };
    let Some(url) = CFURL::from_file_path(path) else {
        return thumbnail;
    };
    unsafe {
        let Some(source) = CGImageSource::with_url(&url, None) else {
            return thumbnail;
        };
        let max = CFNumber::new_i64(i64::from(size.width.max(size.height)));
        let options = CFDictionary::<CFString, CFType>::from_slices(
            &[
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceThumbnailMaxPixelSize,
            ],
            &[CFBoolean::new(true).as_ref(), max.as_ref()],
        );
        if let Some(image) = source.thumbnail_at_index(0, Some(options.as_opaque())) {
            thumbnail.image = pixels(&image, size);
        }
        if path.extension().is_some_and(|ext| ext == "gif") {
            let timeline = gif::timeline(path).ok();
            thumbnail.duration = timeline.and_then(|line| duration(line.range().end as f64 / 1e9));
        }
    }
    thumbnail
}

#[allow(deprecated)]
fn video_thumbnail(path: &Path, size: PixelSize) -> Thumbnail {
    let mut thumbnail = Thumbnail {
        image: None,
        duration: None,
    };
    let Some(url) = CFURL::from_file_path(path) else {
        return thumbnail;
    };
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(url.as_ref(), None);
        thumbnail.duration = duration(asset.duration().seconds());
        let generator =
            AVAssetImageGenerator::initWithAsset(AVAssetImageGenerator::alloc(), &asset);
        generator.setAppliesPreferredTrackTransform(true);
        generator.setMaximumSize(CGSize::new(size.width.into(), size.height.into()));
        if let Ok(image) =
            generator.copyCGImageAtTime_actualTime_error(kCMTimeZero, std::ptr::null_mut())
        {
            thumbnail.image = pixels(&image, size);
        }
    }
    thumbnail
}

pub fn pixels(image: &CGImage, limit: PixelSize) -> Option<Image> {
    let width = CGImage::width(Some(image)) as f64;
    let height = CGImage::height(Some(image)) as f64;
    let scale = (f64::from(limit.width) / width)
        .min(f64::from(limit.height) / height)
        .min(1.0);
    let width = (width * scale).round().max(1.0) as usize;
    let height = (height * scale).round().max(1.0) as usize;
    let mut pixels = vec![0; width * height * 4];
    let bgra = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    unsafe {
        let space = CGColorSpace::with_name(Some(kCGColorSpaceSRGB));
        let context = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            space.as_deref(),
            bgra,
        )?;
        CGContext::set_blend_mode(Some(&context), CGBlendMode::Copy);
        CGContext::draw_image(
            Some(&context),
            CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64)),
            Some(image),
        );
    }
    Some(Image::new(
        PixelSize {
            width: width as u32,
            height: height as u32,
        },
        pixels,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_never_replaces_one() {
        let name = format!("shot-publish-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let [temp, to] = ["temp", "to"].map(|name| root.join(name));
        fs::write(&temp, "ours").unwrap();
        fs::write(&to, "theirs").unwrap();
        let taken = publish(&temp, &to).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"theirs");
        fs::remove_file(&to).unwrap();
        publish(&temp, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"ours");
        assert!(!temp.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
