//! Painting with Cairo, text with Pango, and the files of pictures. On any thread.

use std::io;
use std::io::Cursor;

use cairo::{
    Antialias, Context, Extend, FillRule, Filter, FontOptions, Format, HintMetrics, HintStyle,
    ImageSurface, LineCap, LineJoin, Matrix, Operator, SurfacePattern,
};
use pango::prelude::{FontExt as _, FontMapExt as _};
use pango::{FontDescription, Layout, SCALE, Weight};
use papershot_core::canvas::{
    Canvas, Color, Font, Image, Outline, Path, Sampling, Segment, Stroke, TextMeasure,
};
use papershot_core::geometry::{PixelSize, Point, Rect, Size, Transform};
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

/// Of Ubuntu and of Kubuntu.
const FAMILY: &str = "Ubuntu Sans, Noto Sans, Sans";
const INCH: f64 = 0.0254;

pub struct Drawing {
    text: pango::Context,
    /// Ascent and height of a line of size 1: regular, bold. Those of a layout grow with the fonts
    /// that stand in for missing glyphs.
    metrics: [(f64, f64); 2],
}

impl Drawing {
    pub fn new() -> io::Result<Self> {
        const SAMPLE: f64 = 100.0;
        let text = pangocairo::FontMap::default().create_context();
        let mut options = FontOptions::new().map_err(io::Error::other)?;
        options.set_antialias(Antialias::Gray);
        options.set_hint_style(HintStyle::None);
        options.set_hint_metrics(HintMetrics::Off);
        pangocairo::functions::context_set_font_options(&text, Some(&options));
        text.set_round_glyph_positions(false);
        let mut metrics = [(0.0, 0.0); 2];
        for (metrics, bold) in metrics.iter_mut().zip([false, true]) {
            let font = Font { size: SAMPLE, bold };
            let font = text
                .load_font(&description(font))
                .ok_or_else(|| io::Error::other("no font is installed"))?
                .metrics(None);
            let unit = f64::from(SCALE) * SAMPLE;
            let ascent = f64::from(font.ascent()) / unit;
            *metrics = (ascent, ascent + f64::from(font.descent()) / unit);
        }
        Ok(Self { text, metrics })
    }

    pub fn render(
        &self,
        size: PixelSize,
        paint: impl FnOnce(&mut dyn Canvas),
    ) -> io::Result<Image> {
        let mut pixels = vec![0; size.width as usize * size.height as usize * 4];
        let surface = unsafe { surface_of(pixels.as_mut_ptr(), size)? };
        let context = Context::new(&surface).map_err(io::Error::other)?;
        self.paint(&context, paint)?;
        surface.flush();
        drop((context, surface));
        Ok(Image::new(size, pixels))
    }

    pub(crate) fn paint(
        &self,
        context: &Context,
        paint: impl FnOnce(&mut dyn Canvas),
    ) -> io::Result<()> {
        context.set_line_cap(LineCap::Round);
        context.set_line_join(LineJoin::Round);
        context.set_fill_rule(FillRule::EvenOdd);
        paint(&mut CairoCanvas {
            drawing: self,
            context,
            fades: Vec::new(),
        });
        context.status().map_err(io::Error::other)
    }

    fn line(&self, text: &str, font: Font) -> Layout {
        let layout = Layout::new(&self.text);
        layout.set_single_paragraph_mode(true);
        layout.set_font_description(Some(&description(font)));
        layout.set_text(text);
        layout
    }

    /// From the top of the box to that of the layout.
    fn shift(&self, layout: &Layout, font: Font) -> f64 {
        self.metrics[usize::from(font.bold)].0 * font.size - units(layout.baseline())
    }

    /// Where the character at this byte begins.
    pub(crate) fn x_of(&self, text: &str, font: Font, index: usize) -> f64 {
        let place = self.line(text, font).index_to_pos(index as i32);
        units(place.x())
    }

    /// The byte between two characters that is nearest to `x`.
    pub(crate) fn index_at(&self, text: &str, font: Font, x: f64) -> usize {
        let at = (x * f64::from(SCALE)) as i32;
        let (_, index, trailing) = self.line(text, font).xy_to_index(at, 0);
        let index = index as usize;
        let after = text[index..].chars().take(trailing as usize);
        index + after.map(char::len_utf8).sum::<usize>()
    }
}

impl TextMeasure for Drawing {
    fn measure(&self, text: &str, font: Font) -> Size {
        Size {
            width: units(self.line(text, font).size().0),
            height: self.metrics[usize::from(font.bold)].1 * font.size,
        }
    }

    fn ink(&self, text: &str, font: Font) -> Rect {
        let layout = self.line(text, font);
        let (ink, _) = layout.extents();
        Rect::new(
            units(ink.x()),
            units(ink.y()) + self.shift(&layout, font),
            units(ink.width()),
            units(ink.height()),
        )
    }
}

struct CairoCanvas<'a> {
    drawing: &'a Drawing,
    context: &'a Context,
    fades: Vec<f64>,
}

// A failed call leaves its error in the context, which then ignores the rest: `Drawing::paint`
// asks once.
impl CairoCanvas<'_> {
    fn add(&self, path: &Path) {
        self.context.new_path();
        for segment in &path.0 {
            match *segment {
                Segment::Move(p) => self.context.move_to(p.x, p.y),
                Segment::Line(p) => self.context.line_to(p.x, p.y),
                Segment::Cubic(a, b, p) => self.context.curve_to(a.x, a.y, b.x, b.y, p.x, p.y),
                Segment::Close => self.context.close_path(),
            }
        }
    }

    fn ink(&self, color: Color) {
        let unit = |channel: u8| f64::from(channel) / 255.0;
        let [r, g, b, a] = [color.r, color.g, color.b, color.a].map(unit);
        self.context.set_source_rgba(r, g, b, a);
    }
}

impl TextMeasure for CairoCanvas<'_> {
    fn measure(&self, text: &str, font: Font) -> Size {
        self.drawing.measure(text, font)
    }

    fn ink(&self, text: &str, font: Font) -> Rect {
        self.drawing.ink(text, font)
    }
}

impl Canvas for CairoCanvas<'_> {
    fn fill(&mut self, path: &Path, color: Color) {
        self.add(path);
        self.ink(color);
        let _ = self.context.fill();
    }

    fn stroke(&mut self, path: &Path, stroke: Stroke, color: Color) {
        if stroke.width <= 0.0 {
            return;
        }
        self.add(path);
        self.ink(color);
        self.context.set_line_width(stroke.width);
        let dash = stroke.dash.as_ref().map_or(&[][..], |dash| &dash[..]);
        self.context.set_dash(dash, 0.0);
        let _ = self.context.stroke();
    }

    fn image(&mut self, image: &Image, to: Rect, sampling: Sampling) {
        let filter = match sampling {
            Sampling::Smooth => Filter::Good,
            Sampling::Nearest => Filter::Nearest,
        };
        let _ = draw(self.context, image, to, filter);
    }

    fn text(&mut self, text: &str, font: Font, at: Point, color: Color, outline: Option<Outline>) {
        if text.is_empty() {
            return;
        }
        let context = self.context;
        // Glyphs are made for the scale they are shown at.
        pangocairo::functions::update_context(context, &self.drawing.text);
        let layout = self.drawing.line(text, font);
        let top = at.y + self.drawing.shift(&layout, font);
        if let Some(outline) = outline.filter(|outline| outline.width > 0.0) {
            context.new_path();
            context.move_to(at.x, top);
            pangocairo::functions::layout_path(context, &layout);
            self.ink(outline.color);
            context.set_line_width(outline.width * 2.0);
            context.set_dash(&[], 0.0);
            let _ = context.stroke();
        }
        context.move_to(at.x, top);
        self.ink(color);
        pangocairo::functions::show_layout(context, &layout);
        context.new_path();
    }

    fn clip(&mut self, path: &Path) {
        self.add(path);
        self.context.clip();
    }

    fn transform(&mut self, t: Transform) {
        let matrix = Matrix::new(t.scale_x, 0.0, 0.0, t.scale_y, t.dx, t.dy);
        self.context.transform(matrix);
    }

    fn turn(&mut self, at: Point) {
        let matrix = Matrix::new(0.0, 1.0, -1.0, 0.0, at.x, at.y);
        self.context.transform(matrix);
    }

    fn save(&mut self) {
        let _ = self.context.save();
    }

    fn restore(&mut self) {
        let _ = self.context.restore();
    }

    fn begin_group(&mut self, area: Rect, opacity: f64) {
        self.save();
        self.clip(&Path::rect(area));
        self.context.push_group();
        self.fades.push(opacity);
    }

    fn end_group(&mut self) {
        let opacity = self.fades.pop().expect("unbalanced Canvas::end_group");
        if self.context.pop_group_to_source().is_ok() {
            let _ = self.context.paint_with_alpha(opacity);
        }
        self.restore();
    }
}

fn description(font: Font) -> FontDescription {
    let mut description = FontDescription::new();
    description.set_family(FAMILY);
    description.set_absolute_size(font.size * f64::from(SCALE));
    description.set_weight(if font.bold {
        Weight::Bold
    } else {
        Weight::Normal
    });
    description
}

fn units(pango: i32) -> f64 {
    f64::from(pango) / f64::from(SCALE)
}

/// # Safety
/// `pixels`: BGRA8 premultiplied, rows without padding, there for as long as the surface.
pub(crate) unsafe fn surface_of(pixels: *mut u8, size: PixelSize) -> io::Result<ImageSurface> {
    let side = |length: u32| i32::try_from(length).map_err(io::Error::other);
    let (width, height) = (side(size.width)?, side(size.height)?);
    let stride = side(size.width.saturating_mul(4))?;
    unsafe {
        ImageSurface::create_for_data_unsafe(pixels, Format::ARgb32, width, height, stride)
            .map_err(io::Error::other)
    }
}

fn draw(context: &Context, image: &Image, to: Rect, filter: Filter) -> Result<(), cairo::Error> {
    if image.pixels.is_empty() || to.width <= 0.0 || to.height <= 0.0 {
        return Ok(());
    }
    // Only read, and gone before `image`.
    let pixels = image.pixels.as_ptr().cast_mut();
    let Ok(surface) = (unsafe { surface_of(pixels, image.size) }) else {
        return Err(cairo::Error::InvalidSize);
    };
    let (width, height) = (f64::from(image.size.width), f64::from(image.size.height));
    let picture = SurfacePattern::create(&surface);
    picture.set_filter(filter);
    // Else the outermost pixels fade into nothing when it is stretched.
    picture.set_extend(Extend::Pad);
    context.save()?;
    context.translate(to.x, to.y);
    context.scale(to.width / width, to.height / height);
    context.set_source(&picture)?;
    context.rectangle(0.0, 0.0, width, height);
    context.fill()?;
    context.restore()
}

/// With the scale in it, as 72 dpi × `scale`; fast rather than small.
pub fn png(image: &Image, scale: f64) -> io::Result<Vec<u8>> {
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for &[b, g, r, a] in image.pixels.as_chunks::<4>().0 {
        let straight = |channel: u8| match a {
            0 | 255 => channel,
            a => ((u32::from(channel) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
        };
        pixels.extend([straight(r), straight(g), straight(b), a]);
    }
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, image.size.width, image.size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let density = (72.0 * scale / INCH).round() as u32;
    encoder.set_pixel_dims(Some(png::PixelDimensions {
        xppu: density,
        yppu: density,
        unit: png::Unit::Meter,
    }));
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(file)
}

/// And its scale: 1 when the file has none.
pub fn decode(png: &[u8]) -> io::Result<(Image, f64)> {
    let mut decoder = png::Decoder::new(Cursor::new(png));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let room = reader
        .output_buffer_size()
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut data = vec![0; room];
    let frame = reader.next_frame(&mut data)?;
    data.truncate(frame.buffer_size());
    let scale = match reader.info().pixel_dims {
        Some(density) if density.unit == png::Unit::Meter && density.xppu > 0 => {
            // Whole pixels per metre: 143.99 dpi is 2.
            (f64::from(density.xppu) * INCH / 72.0 * 1000.0).round() / 1000.0
        }
        _ => 1.0,
    };
    let size = PixelSize {
        width: frame.width,
        height: frame.height,
    };
    let mut pixels = Vec::with_capacity(size.width as usize * size.height as usize * 4);
    let mut add = |[r, g, b, a]: [u8; 4]| {
        let ready = |channel: u8| ((u32::from(channel) * u32::from(a) + 127) / 255) as u8;
        pixels.extend([ready(b), ready(g), ready(r), a]);
    };
    match frame.color_type {
        png::ColorType::Rgba => data.as_chunks::<4>().0.iter().copied().for_each(add),
        png::ColorType::Rgb => {
            let all = data.as_chunks::<3>().0.iter();
            all.for_each(|&[r, g, b]| add([r, g, b, 255]));
        }
        png::ColorType::GrayscaleAlpha => {
            let all = data.as_chunks::<2>().0.iter();
            all.for_each(|&[grey, a]| add([grey, grey, grey, a]));
        }
        png::ColorType::Grayscale => data.iter().for_each(|&grey| add([grey, grey, grey, 255])),
        png::ColorType::Indexed => return Err(io::ErrorKind::InvalidData.into()),
    }
    Ok((Image::new(size, pixels), scale))
}

pub fn decode_jpeg(jpeg: &[u8]) -> io::Result<Image> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(Cursor::new(jpeg), options);
    let pixels = decoder.decode().map_err(io::Error::other)?;
    let (width, height) = decoder.dimensions().ok_or(io::ErrorKind::InvalidData)?;
    let size = PixelSize {
        width: width as u32,
        height: height as u32,
    };
    Ok(Image::new(size, pixels))
}

pub fn jpeg(image: &Image) -> io::Result<Vec<u8>> {
    let side = |length: u32| u16::try_from(length).map_err(io::Error::other);
    let (width, height) = (side(image.size.width)?, side(image.size.height)?);
    let mut file = Vec::new();
    jpeg_encoder::Encoder::new(&mut file, 80)
        .encode(&image.pixels, width, height, jpeg_encoder::ColorType::Bgra)
        .map_err(io::Error::other)?;
    Ok(file)
}

/// Inside `size`, never larger than it is.
pub fn shrink(image: &Image, size: PixelSize) -> io::Result<Image> {
    let part = |all: u32, own: u32| f64::from(all) / f64::from(own.max(1));
    let scale = part(size.width, image.size.width).min(part(size.height, image.size.height));
    if scale >= 1.0 {
        return Ok(image.clone());
    }
    let side = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
    let size = PixelSize {
        width: side(image.size.width),
        height: side(image.size.height),
    };
    let mut pixels = vec![0; size.width as usize * size.height as usize * 4];
    let surface = unsafe { surface_of(pixels.as_mut_ptr(), size)? };
    let context = Context::new(&surface).map_err(io::Error::other)?;
    context.set_operator(Operator::Source);
    draw(&context, image, size.into(), Filter::Best).map_err(io::Error::other)?;
    surface.flush();
    drop((context, surface));
    Ok(Image::new(size, pixels))
}
