use std::fs::{self, File};
use std::io::{BufReader, Cursor};
use std::path::Path;

/// Of the longer side.
const SIDE: u32 = 512;
const MAX_SIDE: u32 = 65_535;
const MAX_PIXELS: u64 = 100_000_000;
const DECODER_BYTES: usize = 16 * 1024 * 1024;

type Failure = Box<dyn std::error::Error>;

/// A JPEG of the PNG, of the first frame of the GIF or of the JPEG poster. Rows are read one by
/// one: a whole decoded screenshot would take more memory than the rest of the server.
pub fn draw(path: &Path) -> Result<Vec<u8>, Failure> {
    let file = || Ok::<_, Failure>(BufReader::new(File::open(path)?));
    let mut head = [0; 3];
    std::io::Read::read_exact(&mut file()?, &mut head)?;
    match &head {
        b"GIF" => gif(file()?),
        [0xff, ..] => jpeg(path),
        _ => png(file()?),
    }
}

fn png(file: BufReader<File>) -> Result<Vec<u8>, Failure> {
    let limits = png::Limits {
        bytes: DECODER_BYTES,
    };
    let mut decoder = png::Decoder::new_with_limits(file, limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let (width, height, interlaced) = {
        let info = decoder.read_header_info()?;
        (info.width, info.height, info.interlaced)
    };
    let mut small = Small::new(width, height, interlaced)?;
    let mut reader = decoder.read_info()?;
    let samples = reader.output_color_type().0.samples();
    while let Some(row) = reader.next_row()? {
        small.add(row.data().chunks_exact(samples).map(|pixel| match *pixel {
            [grey] => [grey; 3],
            [grey, alpha] => on_white([grey; 3], alpha),
            [r, g, b] => [r, g, b],
            [r, g, b, alpha] => on_white([r, g, b], alpha),
            _ => [0; 3],
        }));
    }
    small.encode()
}

fn gif(file: BufReader<File>) -> Result<Vec<u8>, Failure> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(file)?;
    let frame = decoder.next_frame_info()?.ok_or("no frame")?;
    let (width, height) = (frame.width.into(), frame.height.into());
    let mut small = Small::new(width, height, frame.interlaced)?;
    let mut row = vec![0; width as usize * 4];
    for _ in 0..height {
        if !decoder.fill_buffer(&mut row)? {
            return Err("a cut frame".into());
        }
        let pixels = row.as_chunks::<4>().0.iter();
        small.add(pixels.map(|&[r, g, b, alpha]| on_white([r, g, b], alpha)));
    }
    small.encode()
}

/// Only posters: 1280×720 at most, so it is decoded whole.
fn jpeg(path: &Path) -> Result<Vec<u8>, Failure> {
    let mut decoder = zune_jpeg::JpegDecoder::new(Cursor::new(fs::read(path)?));
    let pixels = decoder.decode()?;
    let (width, height) = decoder.output_dimensions().ok_or("no size")?;
    let samples = decoder
        .output_colorspace()
        .ok_or("no colours")?
        .num_components();
    if width == 0 || samples != 3 {
        return Err("not a colour picture".into());
    }
    let mut small = Small::new(width as u32, height as u32, false)?;
    for row in pixels.chunks_exact(width * samples) {
        small.add(row.as_chunks::<3>().0.iter().copied());
    }
    small.encode()
}

fn on_white(color: [u8; 3], alpha: u8) -> [u8; 3] {
    let alpha = u32::from(alpha);
    color.map(|value| ((u32::from(value) * alpha + 255 * (255 - alpha)) / 255) as u8)
}

/// Each of its pixels is the mean of those it covers.
struct Small {
    from: (u32, u32),
    to: (u32, u32),
    rows: u32,
    /// Red, green, blue and the number of pixels for the row in the making.
    sums: Vec<[u32; 4]>,
    pixels: Vec<u8>,
}

impl Small {
    fn new(width: u32, height: u32, interlaced: bool) -> Result<Self, Failure> {
        let longest = width.max(height);
        let pixels = u64::from(width) * u64::from(height);
        if interlaced || pixels == 0 || pixels > MAX_PIXELS || longest > MAX_SIDE {
            return Err("a picture of an unusual kind or size".into());
        }
        let fit = |side: u32| (side * SIDE.min(longest) / longest).max(1);
        let to = (fit(width), fit(height));
        Ok(Self {
            from: (width, height),
            to,
            rows: 0,
            sums: vec![[0; 4]; to.0 as usize],
            pixels: Vec::with_capacity((to.0 * to.1 * 3) as usize),
        })
    }

    fn add(&mut self, row: impl Iterator<Item = [u8; 3]>) {
        for (x, [r, g, b]) in (0..self.from.0).zip(row) {
            let sum = &mut self.sums[(x * self.to.0 / self.from.0) as usize];
            for (sum, value) in sum.iter_mut().zip([r, g, b, 1]) {
                *sum += u32::from(value);
            }
        }
        let place = |row: u32| row * self.to.1 / self.from.1;
        self.rows += 1;
        if place(self.rows) > place(self.rows - 1) {
            for sum in &mut self.sums {
                let [r, g, b, count] = std::mem::take(sum);
                self.pixels
                    .extend([r, g, b].map(|value| (value / count.max(1)) as u8));
            }
        }
    }

    fn encode(self) -> Result<Vec<u8>, Failure> {
        let (width, height) = self.to;
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 80).encode(
            &self.pixels,
            width as u16,
            height as u16,
            jpeg_encoder::ColorType::Rgb,
        )?;
        Ok(jpeg)
    }
}
