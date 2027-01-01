use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use ::gif::{DisposalMethod, EncodingError, Frame, Repeat};
use quantette::color_map::IndexedColorMap;
use quantette::deps::palette::Srgb;
use quantette::wu::{BinnerU8x3, WuU8x3};

use crate::canvas::Image;
use crate::editor::trim::{Range, SECOND, Stop, Timeline};
use crate::geometry::{PixelRect, PixelSize};
use crate::history::Hold;
use crate::recorder::HOLD;

const TRAILER: u8 = 0x3B;
const MAX_DELAY_CS: u128 = u16::MAX as u128;
// Safari and Chromium slow down 0 and 1 centisecond delays.
const MIN_DELAY_CS: u128 = 2;
const TICK_NS: u64 = SECOND / 100;

pub fn timeline(path: &Path) -> io::Result<Timeline> {
    let mut decoder = decoder(File::open(path)?, true)?;
    let mut boundaries = vec![0];
    while let Some(frame) = decoder.next_frame_info().map_err(io::Error::other)? {
        boundaries.push(boundaries.last().unwrap() + u64::from(frame.delay) * TICK_NS);
    }
    Timeline::new(boundaries)
}

fn decoder(file: File, skip: bool) -> io::Result<::gif::Decoder<BufReader<File>>> {
    let mut options = ::gif::DecodeOptions::new();
    options.check_frame_consistency(true);
    options.skip_frame_decoding(skip);
    options
        .read_info(BufReader::new(file))
        .map_err(io::Error::other)
}

pub struct Preview {
    decoder: ::gif::Decoder<BufReader<File>>,
    picture: Image,
    next: usize,
}

impl Preview {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::new(File::open(path)?)
    }

    fn new(mut file: File) -> io::Result<Self> {
        file.rewind()?;
        let decoder = decoder(file, false)?;
        let size = PixelSize {
            width: decoder.width().into(),
            height: decoder.height().into(),
        };
        let picture = Image::new(
            size,
            vec![255; size.width as usize * size.height as usize * 4],
        );
        Ok(Self {
            decoder,
            picture,
            next: 0,
        })
    }

    pub fn picture(&mut self, frame: usize) -> io::Result<Image> {
        self.picture_until(frame, None)
    }

    fn picture_until(&mut self, frame: usize, stop: Option<&Stop>) -> io::Result<Image> {
        while self.next <= frame {
            if stop.is_some_and(Stop::is_asked) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self
                .decoder
                .read_next_frame()
                .map_err(io::Error::other)?
                .is_none()
            {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let palette = self.decoder.palette().map_err(io::Error::other)?;
            let frame = self.decoder.current_frame_info().unwrap();
            if frame.width == 0
                || !matches!(frame.dispose, DisposalMethod::Keep | DisposalMethod::Any)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let pixels = Arc::make_mut(&mut self.picture.pixels);
            let width = self.picture.size.width as usize;
            for (row, indices) in frame
                .buffer
                .chunks_exact(usize::from(frame.width))
                .enumerate()
            {
                let begin = 4 * ((row + usize::from(frame.top)) * width + usize::from(frame.left));
                for (pixel, &index) in pixels[begin..begin + 4 * indices.len()]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(indices)
                {
                    if Some(index) == frame.transparent {
                        continue;
                    }
                    let at = usize::from(index) * 3;
                    let colour = palette.get(at..at + 3).ok_or(io::ErrorKind::InvalidData)?;
                    pixel.copy_from_slice(&[colour[2], colour[1], colour[0], 255]);
                }
            }
            self.next += 1;
        }
        Ok(self.picture.clone())
    }
}

/// Shows the frames of a file. A thread decodes them, only the latest one asked for.
pub struct Player {
    timeline: Timeline,
    wake: SyncSender<()>,
    requested: Arc<AtomicUsize>,
    stop: Stop,
    /// Since when, from where and until where it plays.
    playback: Option<(Instant, u64, u64)>,
}

impl Player {
    /// `post` runs on the thread; an error is the last call.
    pub fn start(
        path: PathBuf,
        timeline: Timeline,
        hold: Hold,
        post: impl Fn(io::Result<Image>) + Send + 'static,
    ) -> io::Result<Self> {
        // A new name does not reach `path`.
        let file = File::open(path)?;
        let (wake, requests) = mpsc::sync_channel(1);
        let requested = Arc::new(AtomicUsize::new(usize::MAX));
        let latest = requested.clone();
        let stop = Stop::default();
        let playing = stop.clone();
        thread::Builder::new()
            .name("gif-preview".into())
            .spawn(move || {
                let _hold = hold;
                let mut decoder = None;
                let mut previous = 0;
                while requests.recv().is_ok() && !playing.is_asked() {
                    let frame = latest.load(Ordering::Relaxed);
                    let picture = (|| {
                        if decoder.is_none() || frame < previous {
                            decoder = Some(Preview::new(file.try_clone()?)?);
                        }
                        decoder
                            .as_mut()
                            .unwrap()
                            .picture_until(frame, Some(&playing))
                    })();
                    if playing.is_asked() {
                        break;
                    }
                    previous = frame;
                    let failed = picture.is_err();
                    if failed || latest.load(Ordering::Relaxed) == frame {
                        post(picture);
                    }
                    if failed {
                        break;
                    }
                }
            })?;
        Ok(Self {
            timeline,
            wake,
            requested,
            stop,
            playback: None,
        })
    }

    pub fn seek(&self, at: u64) {
        let frame = self.timeline.frame_at(at);
        if self.requested.swap(frame, Ordering::Relaxed) != frame {
            let _ = self.wake.try_send(());
        }
    }

    pub fn play(&mut self, range: Range, at: u64) {
        self.seek(at);
        self.playback = Some((Instant::now(), at, range.end));
    }

    pub fn pause(&mut self) {
        self.playback = None;
    }

    pub fn tick(&self) -> Option<u64> {
        let (began, start, end) = self.playback?;
        let at = start.saturating_add(began.elapsed().as_nanos() as u64);
        self.seek(at.min(end - 1));
        Some(at)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.ask();
    }
}

pub fn strip(
    path: &Path,
    timeline: &Timeline,
    stop: Option<&Stop>,
    shrink: impl Fn(&Image) -> Option<Image>,
) -> io::Result<Vec<Image>> {
    let mut preview = Preview::open(path)?;
    let mut strip = Vec::new();
    for at in timeline.thumbs() {
        let picture = preview.picture_until(timeline.frame_at(at), stop)?;
        strip.extend(shrink(&picture));
    }
    Ok(strip)
}

pub fn trim(
    from: &Path,
    to: &Path,
    range: Range,
    timeline: &Timeline,
    stop: &Stop,
) -> io::Result<()> {
    let go_on = || match stop.is_asked() {
        true => Err(io::Error::from(io::ErrorKind::Interrupted)),
        false => Ok(()),
    };
    let first = timeline.frame_at(range.start);
    let last = timeline.frame_at(range.end.saturating_sub(1));
    if range.start >= range.end || range.end > timeline.range().end {
        return Err(invalid_input("The trim is outside the GIF."));
    }
    let mut preview = Preview::open(from)?;
    let picture = preview.picture_until(first, Some(stop))?;
    let mut frames = decoder(File::open(from)?, true)?;
    let palette = frames.global_palette().unwrap_or_default();
    let mut writer = ::gif::Encoder::new(
        File::create_new(to)?,
        frames.width(),
        frames.height(),
        palette,
    )
    .map_err(encoding_error)?;
    writer.set_repeat(frames.repeat()).map_err(encoding_error)?;
    for i in 0..=last {
        go_on()?;
        let frame = frames
            .read_next_frame()
            .map_err(io::Error::other)?
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        if i < first {
            continue;
        }
        if i == first {
            let mut complete = rectangle_frame(
                PixelRect {
                    x: 0,
                    y: 0,
                    width: picture.size.width,
                    height: picture.size.height,
                },
                picture.size.width as usize,
                &picture
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&[b, g, r, a]| [r, g, b, a])
                    .collect::<Vec<_>>(),
                &[],
                &mut Vec::new(),
            );
            complete.delay = frame.delay;
            writer.write_frame(&complete).map_err(encoding_error)?;
        } else {
            writer
                .write_lzw_pre_encoded_frame(frame)
                .map_err(encoding_error)?;
        }
    }
    writer.into_inner().map_err(encoding_error)?;
    Ok(())
}

pub struct Encoder<W: Write> {
    writer: Option<::gif::Encoder<W>>,
    source_size: PixelSize,
    size: PixelSize,
    start: Duration,
    last_timestamp: Duration,
    pending_start_cs: u128,
    pending: Frame<'static>,
    previous: Vec<[u8; 4]>,
    current: Vec<[u8; 4]>,
    changed: Vec<Srgb<u8>>,
}

impl<W: Write> Encoder<W> {
    /// Timestamps are presentation times from a common clock. The caller samples at the desired fps.
    /// The first frame fixes the source size. The output is opaque, composited over white.
    pub fn new(writer: W, first: &Image, timestamp: Duration, max_width: u16) -> io::Result<Self> {
        let source_size = first.size;
        let width = source_size.width.min(u32::from(max_width));
        if width == 0 || source_size.height == 0 || !valid_buffer(first) {
            return Err(invalid_input("empty or malformed GIF source image"));
        }
        let source_width = u64::from(source_size.width);
        let height =
            (u64::from(source_size.height) * u64::from(width) + source_width / 2) / source_width;
        let height = u16::try_from(height.max(1))
            .map_err(|_| invalid_input("GIF output height exceeds 65535"))?;
        let size = PixelSize {
            width,
            height: height.into(),
        };

        let mut writer =
            ::gif::Encoder::new(writer, width as u16, height, &[0; 6]).map_err(encoding_error)?;
        writer
            .set_repeat(Repeat::Infinite)
            .map_err(encoding_error)?;

        let mut previous = Vec::new();
        resize(first, size, &mut previous);
        let mut changed = Vec::new();
        let pending = rectangle_frame(
            PixelRect {
                x: 0,
                y: 0,
                width: size.width,
                height: size.height,
            },
            size.width as usize,
            &previous,
            &[],
            &mut changed,
        );
        Ok(Self {
            writer: Some(writer),
            source_size,
            size,
            start: timestamp,
            last_timestamp: timestamp,
            pending_start_cs: 0,
            pending,
            previous,
            current: Vec::new(),
            changed,
        })
    }

    /// Submit a frame at a strictly increasing timestamp. Changes less than 2 GIF ticks
    /// after the pending frame's rounded timestamp are skipped.
    pub fn push_frame(&mut self, image: &Image, timestamp: Duration) -> io::Result<()> {
        if self.writer.is_none() {
            return Err(io::Error::other("GIF writer has failed"));
        }
        if timestamp <= self.last_timestamp {
            return Err(invalid_input("GIF frame timestamps must increase"));
        }
        if image.size != self.source_size || !valid_buffer(image) {
            return Err(invalid_input(
                "GIF frames must match the first frame's size",
            ));
        }
        let at_cs = centiseconds(timestamp - self.start);
        self.last_timestamp = timestamp;
        // `hold` can be ahead of a frame that was still on its way.
        let delay_cs = at_cs.saturating_sub(self.pending_start_cs);
        if delay_cs < MIN_DELAY_CS {
            return Ok(());
        }

        resize(image, self.size, &mut self.current);
        let Some(rect) = changed_rect(self.size, &self.previous, &self.current) else {
            return Ok(());
        };
        self.flush_pending(delay_cs)?;
        self.pending = rectangle_frame(
            rect,
            self.size.width as usize,
            &self.current,
            &self.previous,
            &mut self.changed,
        );
        self.pending_start_cs = at_cs;
        std::mem::swap(&mut self.previous, &mut self.current);
        Ok(())
    }

    /// Writes the last frame out as shown until `at`: it otherwise waits for the next change.
    pub fn hold(&mut self, at: Duration) -> io::Result<()> {
        let at_cs = centiseconds(at.saturating_sub(self.start));
        let delay_cs = at_cs.saturating_sub(self.pending_start_cs);
        if delay_cs >= MIN_DELAY_CS {
            self.flush_pending(delay_cs)?;
            self.pending = unchanged();
            self.pending_start_cs = at_cs;
        }
        Ok(())
    }

    /// End is exclusive and uses the same clock as the frames. A last frame gets at least 2 ticks.
    /// Flushes the finished GIF and returns the writer.
    pub fn finish(mut self, end: Duration) -> io::Result<W> {
        if end <= self.last_timestamp {
            return Err(invalid_input("GIF end must follow the last frame"));
        }
        let delay_cs = centiseconds(end - self.start).saturating_sub(self.pending_start_cs);
        self.flush_pending(delay_cs.max(MIN_DELAY_CS))?;
        let mut writer = self
            .writer
            .take()
            .unwrap()
            .into_inner()
            .map_err(encoding_error)?;
        writer.flush()?;
        Ok(writer)
    }

    fn flush_pending(&mut self, mut delay_cs: u128) -> io::Result<()> {
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| io::Error::other("GIF writer has failed"))?;
        let mut frame = &mut self.pending;
        let mut hold = unchanged();
        while delay_cs > 0 {
            let mut part_cs = delay_cs.min(MAX_DELAY_CS);
            // A one-tick remainder would be stretched by browsers.
            if delay_cs - part_cs == 1 {
                part_cs -= 1;
            }
            frame.delay = part_cs as u16;
            writer.write_frame(frame).map_err(encoding_error)?;
            delay_cs -= part_cs;
            frame = &mut hold;
        }
        self.writer = Some(writer);
        Ok(())
    }
}

/// Collects a frame, so that it reaches the file by one call: a kill cannot cut it.
#[derive(Clone, Default)]
struct Buffer(Rc<RefCell<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A file that a kill leaves playable up to its last second; `whole` finishes it then.
pub struct Writer {
    encoder: Encoder<Buffer>,
    buffer: Buffer,
    file: File,
    held: Duration,
}

impl Writer {
    /// `path` must not exist. The rest as in `Encoder::new`.
    pub fn open(
        path: &Path,
        first: &Image,
        timestamp: Duration,
        max_width: u16,
    ) -> io::Result<Self> {
        let buffer = Buffer::default();
        let mut writer = Self {
            encoder: Encoder::new(buffer.clone(), first, timestamp, max_width)?,
            buffer,
            file: File::create_new(path)?,
            held: timestamp,
        };
        writer.write()?;
        Ok(writer)
    }

    fn write(&mut self) -> io::Result<()> {
        self.file.write_all(&self.buffer.0.take())
    }

    pub fn picture(&mut self, image: &Image, timestamp: Duration) -> io::Result<()> {
        self.encoder.push_frame(image, timestamp)?;
        self.write()
    }

    /// By time and not by change: equal pictures write nothing by themselves.
    pub fn advance(&mut self, at: Duration) -> io::Result<()> {
        if at.saturating_sub(self.held) < HOLD {
            return Ok(());
        }
        self.held = at;
        self.encoder.hold(at)?;
        self.write()
    }

    pub fn finish(self, end: Duration) -> io::Result<()> {
        let Self {
            encoder,
            buffer,
            mut file,
            ..
        } = self;
        encoder.finish(end)?;
        file.write_all(&buffer.0.take())?;
        file.sync_all()
    }
}

/// Finishes a file cut by a kill. `InvalidData`: no frame of it is complete.
pub fn whole(path: &Path) -> io::Result<PixelSize> {
    let mut file = File::options().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    let (size, end) = complete(&mut BufReader::new(&file), length)?;
    let mut rest = Vec::new();
    file.seek(SeekFrom::Start(end))?;
    (&file).take(2).read_to_end(&mut rest)?;
    if rest != [TRAILER] {
        // Only the cut frame goes.
        file.set_len(end)?;
        file.seek(SeekFrom::Start(end))?;
        file.write_all(&[TRAILER])?;
        file.sync_all()?;
    }
    Ok(size)
}

/// Size of the picture and length of the file up to the end of its last complete frame, without the
/// trailer. Skips the pixels: the file can be larger than the memory.
fn complete(file: &mut BufReader<&File>, length: u64) -> io::Result<(PixelSize, u64)> {
    fn bytes<const N: usize>(file: &mut BufReader<&File>) -> io::Result<[u8; N]> {
        let mut bytes = [0; N];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    let palette = |flags: u8| {
        if flags & 0x80 == 0 {
            0
        } else {
            3 << ((flags & 7) + 1)
        }
    };
    let blocks = |file: &mut BufReader<&File>| -> io::Result<()> {
        loop {
            let [length] = bytes(file)?;
            if length == 0 {
                return Ok(());
            }
            file.seek_relative(length.into())?;
        }
    };
    let cut = |error: &io::Error| error.kind() == io::ErrorKind::UnexpectedEof;

    let header: [u8; 13] = bytes(file).map_err(|error| match cut(&error) {
        true => io::ErrorKind::InvalidData.into(),
        false => error,
    })?;
    if !header.starts_with(b"GIF8") {
        return Err(io::Error::other("The file is not a GIF."));
    }
    let side = |at: usize| u32::from(u16::from_le_bytes([header[at], header[at + 1]]));
    let size = PixelSize {
        width: side(6),
        height: side(8),
    };
    file.seek_relative(palette(header[10]))?;
    let mut end = None;
    let next = |file: &mut BufReader<&File>| -> io::Result<Option<bool>> {
        match bytes(file)? {
            [0x21] => {
                file.seek_relative(1)?;
                blocks(file)?;
                Ok(Some(false))
            }
            [0x2C] => {
                let place: [u8; 9] = bytes(file)?;
                file.seek_relative(palette(place[8]) + 1)?;
                blocks(file)?;
                Ok(Some(true))
            }
            _ => Ok(None),
        }
    };
    loop {
        match next(file) {
            Ok(Some(picture)) => {
                if picture {
                    end = Some(file.stream_position()?).filter(|end| *end <= length);
                }
            }
            Ok(None) => break,
            Err(error) if cut(&error) => break,
            Err(error) => return Err(error),
        }
    }
    let end = end.ok_or(io::ErrorKind::InvalidData)?;
    Ok((size, end))
}

/// Shows the frame before it for longer.
fn unchanged() -> Frame<'static> {
    Frame {
        width: 1,
        height: 1,
        dispose: DisposalMethod::Keep,
        transparent: Some(0),
        buffer: Cow::Borrowed(&[0]),
        ..Frame::default()
    }
}

fn centiseconds(elapsed: Duration) -> u128 {
    (elapsed.as_nanos() + 5_000_000) / 10_000_000
}

fn valid_buffer(image: &Image) -> bool {
    u64::from(image.size.width) * u64::from(image.size.height) == (image.pixels.len() / 4) as u64
        && image.pixels.len().is_multiple_of(4)
}

fn invalid_input(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn encoding_error(error: EncodingError) -> io::Error {
    match error {
        EncodingError::Io(error) => error,
        error => io::Error::other(error),
    }
}

fn changed_rect(size: PixelSize, previous: &[[u8; 4]], current: &[[u8; 4]]) -> Option<PixelRect> {
    let width = size.width as usize;
    let (mut left, mut top, mut right, mut bottom) = (width, size.height as usize, 0, 0);
    for (y, (old, new)) in previous
        .chunks_exact(width)
        .zip(current.chunks_exact(width))
        .enumerate()
    {
        let mut pairs = old.iter().zip(new);
        if let Some(first) = pairs.position(|(a, b)| a != b) {
            let last = pairs
                .rposition(|(a, b)| a != b)
                .map_or(first, |i| first + 1 + i);
            left = left.min(first);
            right = right.max(last + 1);
            top = top.min(y);
            bottom = y + 1;
        }
    }
    (right > left).then(|| PixelRect {
        x: left as i32,
        y: top as i32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

fn rectangle_frame(
    rect: PixelRect,
    stride: usize,
    current: &[[u8; 4]],
    previous: &[[u8; 4]],
    changed: &mut Vec<Srgb<u8>>,
) -> Frame<'static> {
    let mut buffer = Vec::with_capacity(rect.width as usize * rect.height as usize);
    changed.clear();
    for y in rect.y as usize..rect.y as usize + rect.height as usize {
        let start = y * stride + rect.x as usize;
        let row = start..start + rect.width as usize;
        let old = previous.get(row.clone()).unwrap_or_default();
        for (x, pixel) in current[row].iter().enumerate() {
            if old.get(x) == Some(pixel) {
                buffer.push(u8::MAX);
            } else {
                buffer.push(0);
                changed.push(Srgb::new(pixel[0], pixel[1], pixel[2]));
            }
        }
    }

    let has_holes = changed.len() < buffer.len();
    let palette_limit = 256 - usize::from(has_holes);
    let mut exact = HashMap::new();
    let mut palette = Vec::new();
    let mut use_quantizer = false;
    for pixel in changed.iter() {
        let count = exact.len();
        if let std::collections::hash_map::Entry::Vacant(entry) =
            exact.entry(pixel.into_components())
        {
            if count == palette_limit {
                use_quantizer = true;
                break;
            }
            entry.insert(count as u8);
            palette.extend_from_slice(&[pixel.red, pixel.green, pixel.blue]);
        }
    }
    let color_map = use_quantizer.then(|| {
        WuU8x3::run_slice(changed, BinnerU8x3::rgb())
            .unwrap()
            .color_map((palette_limit as u16).try_into().unwrap())
    });
    if let Some(color_map) = &color_map {
        palette.clear();
        palette.extend(
            color_map
                .palette()
                .iter()
                .flat_map(|pixel| [pixel.red, pixel.green, pixel.blue]),
        );
    }

    // The transparent index is outside the quantizer's palette.
    let transparent = has_holes.then(|| {
        let index = (palette.len() / 3) as u8;
        palette.extend_from_slice(&[0; 3]);
        index
    });
    let mut pixels = changed.iter();
    for index in &mut buffer {
        *index = if *index == u8::MAX {
            transparent.unwrap()
        } else {
            let pixel = pixels.next().unwrap();
            match &color_map {
                Some(color_map) => color_map.palette_index(pixel),
                None => exact[&pixel.into_components()],
            }
        };
    }

    Frame {
        left: rect.x as u16,
        top: rect.y as u16,
        width: rect.width as u16,
        height: rect.height as u16,
        dispose: DisposalMethod::Keep,
        transparent,
        palette: Some(palette),
        buffer: Cow::Owned(buffer),
        ..Frame::default()
    }
}

fn resize(image: &Image, size: PixelSize, output: &mut Vec<[u8; 4]>) {
    let (pixels, _) = image.pixels.as_chunks::<4>();
    let (source_width, source_height) = (image.size.width as usize, image.size.height as usize);
    let (width, height) = (size.width as usize, size.height as usize);
    output.clear();
    output.reserve(width * height);
    if size == image.size {
        output.extend(pixels.iter().map(|&[b, g, r, a]| {
            let white = 255 - a;
            [
                r.saturating_add(white),
                g.saturating_add(white),
                b.saturating_add(white),
                255,
            ]
        }));
        return;
    }

    // In integer grid units, each source column is width units wide and each output
    // column is source_width units wide. The same applies to the rows.
    let area = source_width * source_height;
    for y in 0..height {
        let (top, bottom) = (y * source_height, (y + 1) * source_height);
        for x in 0..width {
            let (left, right) = (x * source_width, (x + 1) * source_width);
            let mut sum = [0; 3];
            for sy in top / height..bottom.div_ceil(height) {
                let row = &pixels[sy * source_width..(sy + 1) * source_width];
                let vertical = bottom.min((sy + 1) * height) - top.max(sy * height);
                for (sx, &[b, g, r, a]) in row
                    .iter()
                    .enumerate()
                    .take(right.div_ceil(width))
                    .skip(left / width)
                {
                    let horizontal = right.min((sx + 1) * width) - left.max(sx * width);
                    let weight = horizontal * vertical;
                    let white = 255 - a;
                    sum[0] += weight * usize::from(r.saturating_add(white));
                    sum[1] += weight * usize::from(g.saturating_add(white));
                    sum[2] += weight * usize::from(b.saturating_add(white));
                }
            }
            let [r, g, b] = sum.map(|sum| ((sum + area / 2) / area) as u8);
            output.push([r, g, b, 255]);
        }
    }
}

#[cfg(test)]
mod tests;
