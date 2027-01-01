use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut};
use std::sync::Arc;

use objc2_core_foundation::{
    CFAttributedString, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
    CGAffineTransform, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGBitmapInfo, CGColor,
    CGColorRenderingIntent, CGColorSpace, CGContext, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGInterpolationQuality, CGLineCap, CGLineJoin, CGTextDrawingMode,
    kCGColorSpaceSRGB,
};
use objc2_core_text::{
    CTFont, CTFontUIFontType, CTLine, CTLineBoundsOptions, kCTFontAttributeName,
    kCTForegroundColorFromContextAttributeName,
};
use objc2_image_io::{
    CGImageDestination, kCGImageDestinationLossyCompressionQuality, kCGImagePropertyDPIHeight,
    kCGImagePropertyDPIWidth,
};
use papershot_core::canvas::{
    Canvas, Color, Font, Image, Outline, Path, Sampling, Segment, Stroke, TextMeasure,
};
use papershot_core::document::whole_part;
use papershot_core::geometry::{PixelSize, Point, Rect, Size, Transform};

use crate::memory::growing_data;

const BGRA: u32 = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;

pub struct CoreText;

impl TextMeasure for CoreText {
    fn measure(&self, text: &str, font: Font) -> Size {
        Line::new(text, font).size
    }

    fn ink(&self, text: &str, font: Font) -> Rect {
        let line = Line::new(text, font);
        // From the start of the baseline, y up.
        let ink = unsafe {
            line.line
                .bounds_with_options(CTLineBoundsOptions::UseGlyphPathBounds)
        };
        let top = line.ascent - ink.origin.y - ink.size.height;
        Rect::new(ink.origin.x, top, ink.size.width, ink.size.height)
    }
}

/// The largest image a window has painted: its capture, in every paint the same one.
pub struct Picture {
    image: Image,
    native: CFRetained<CGImage>,
    used: bool,
}

pub struct CgCanvas<'a> {
    context: &'a CGContext,
    picture: Option<&'a RefCell<Option<Picture>>>,
}

impl<'a> CgCanvas<'a> {
    /// `context` must already map physical pixels with y down.
    pub fn new(context: &'a CGContext) -> Self {
        CGContext::set_line_cap(Some(context), CGLineCap::Round);
        CGContext::set_line_join(Some(context), CGLineJoin::Round);
        Self {
            context,
            picture: None,
        }
    }

    pub fn keeping(context: &'a CGContext, picture: &'a RefCell<Option<Picture>>) -> Self {
        // Another crop or cover makes another one, maybe smaller.
        let mut kept = picture.borrow_mut();
        *kept = kept.take().filter(|kept| kept.used);
        if let Some(kept) = &mut *kept {
            kept.used = false;
        }
        drop(kept);
        Self {
            picture: Some(picture),
            ..Self::new(context)
        }
    }

    fn native(&self, image: &Image) -> Option<CFRetained<CGImage>> {
        let Some(picture) = self.picture else {
            return cg_image(image);
        };
        let mut picture = picture.borrow_mut();
        let largest = match &mut *picture {
            Some(kept) if Arc::ptr_eq(&kept.image.pixels, &image.pixels) => {
                kept.used = true;
                return Some(kept.native.clone());
            }
            Some(kept) => image.pixels.len() > kept.image.pixels.len(),
            None => true,
        };
        let native = cg_image(image)?;
        if largest {
            *picture = Some(Picture {
                image: image.clone(),
                native: native.clone(),
                used: true,
            });
        }
        Some(native)
    }

    fn cg(&self) -> Option<&CGContext> {
        Some(self.context)
    }

    fn add(&self, path: &Path) {
        CGContext::begin_path(self.cg());
        for segment in &path.0 {
            match *segment {
                Segment::Move(p) => CGContext::move_to_point(self.cg(), p.x, p.y),
                Segment::Line(p) => CGContext::add_line_to_point(self.cg(), p.x, p.y),
                Segment::Cubic(a, b, p) => {
                    CGContext::add_curve_to_point(self.cg(), a.x, a.y, b.x, b.y, p.x, p.y);
                }
                Segment::Close => CGContext::close_path(self.cg()),
            }
        }
    }
}

impl TextMeasure for CgCanvas<'_> {
    fn measure(&self, text: &str, font: Font) -> Size {
        CoreText.measure(text, font)
    }

    fn ink(&self, text: &str, font: Font) -> Rect {
        CoreText.ink(text, font)
    }
}

impl Canvas for CgCanvas<'_> {
    fn fill(&mut self, path: &Path, color: Color) {
        self.add(path);
        CGContext::set_fill_color_with_color(self.cg(), Some(&cg_color(color)));
        CGContext::eo_fill_path(self.cg());
    }

    fn stroke(&mut self, path: &Path, stroke: Stroke, color: Color) {
        let dash = stroke.dash.as_ref().map_or(&[][..], |dash| &dash[..]);
        // CoreGraphics copies the lengths.
        unsafe { CGContext::set_line_dash(self.cg(), 0.0, dash.as_ptr(), dash.len()) };
        CGContext::set_line_width(self.cg(), stroke.width);
        CGContext::set_stroke_color_with_color(self.cg(), Some(&cg_color(color)));
        self.add(path);
        CGContext::stroke_path(self.cg());
    }

    fn image(&mut self, image: &Image, to: Rect, sampling: Sampling) {
        let pixels = CGContext::ctm(self.cg());
        let shown = PixelSize {
            width: (to.width * pixels.a.abs()).round() as u32,
            height: (to.height * pixels.d.abs()).round() as u32,
        };
        let quality = match sampling {
            // High spreads a line over its neighbours even where Medium is the plain average.
            Sampling::Smooth if whole_part(shown, image.size).is_some() => {
                CGInterpolationQuality::Medium
            }
            Sampling::Smooth => CGInterpolationQuality::High,
            Sampling::Nearest => CGInterpolationQuality::None,
        };
        let image = self.native(image);
        CGContext::save_g_state(self.cg());
        CGContext::set_interpolation_quality(self.cg(), quality);
        // Images and glyphs are drawn y up.
        CGContext::translate_ctm(self.cg(), to.x, to.bottom());
        CGContext::scale_ctm(self.cg(), 1.0, -1.0);
        let rect = CGRect::new(CGPoint::ZERO, CGSize::new(to.width, to.height));
        CGContext::draw_image(self.cg(), rect, image.as_deref());
        CGContext::restore_g_state(self.cg());
    }

    fn text(&mut self, text: &str, font: Font, at: Point, color: Color, outline: Option<Outline>) {
        let line = Line::new(text, font);
        let draw = |mode| {
            CGContext::set_text_drawing_mode(self.cg(), mode);
            CGContext::set_text_position(self.cg(), at.x, at.y + line.ascent);
            unsafe { line.line.draw(self.context) };
        };
        let flip = CGAffineTransform {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: -1.0,
            tx: 0.0,
            ty: 0.0,
        };
        CGContext::set_text_matrix(self.cg(), flip);
        if let Some(outline) = outline {
            unsafe { CGContext::set_line_dash(self.cg(), 0.0, null(), 0) };
            CGContext::set_line_width(self.cg(), outline.width * 2.0);
            CGContext::set_stroke_color_with_color(self.cg(), Some(&cg_color(outline.color)));
            draw(CGTextDrawingMode::Stroke);
        }
        CGContext::set_fill_color_with_color(self.cg(), Some(&cg_color(color)));
        draw(CGTextDrawingMode::Fill);
    }

    fn clip(&mut self, path: &Path) {
        self.add(path);
        CGContext::eo_clip(self.cg());
    }

    fn transform(&mut self, t: Transform) {
        let matrix = CGAffineTransform {
            a: t.scale_x,
            b: 0.0,
            c: 0.0,
            d: t.scale_y,
            tx: t.dx,
            ty: t.dy,
        };
        CGContext::concat_ctm(self.cg(), matrix);
    }

    fn turn(&mut self, at: Point) {
        let matrix = CGAffineTransform {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            tx: at.x,
            ty: at.y,
        };
        CGContext::concat_ctm(self.cg(), matrix);
    }

    fn save(&mut self) {
        CGContext::save_g_state(self.cg());
    }

    fn restore(&mut self) {
        CGContext::restore_g_state(self.cg());
    }

    fn begin_group(&mut self, area: Rect, opacity: f64) {
        let origin = CGPoint::new(area.x, area.y);
        let area = CGRect::new(origin, CGSize::new(area.width, area.height));
        CGContext::save_g_state(self.cg());
        CGContext::clip_to_rect(self.cg(), area);
        CGContext::set_alpha(self.cg(), opacity);
        unsafe { CGContext::begin_transparency_layer_with_rect(self.cg(), area, None) };
    }

    fn end_group(&mut self) {
        CGContext::end_transparency_layer(self.cg());
        CGContext::restore_g_state(self.cg());
    }
}

struct Line {
    line: CFRetained<CTLine>,
    ascent: f64,
    size: Size,
}

impl Line {
    fn new(text: &str, font: Font) -> Self {
        let kind = if font.bold {
            CTFontUIFontType::EmphasizedSystem
        } else {
            CTFontUIFontType::System
        };
        unsafe {
            let font = CTFont::new_ui_font_for_language(kind, font.size, None)
                .expect("the system font exists");
            let ascent = font.ascent();
            let height = ascent + font.descent() + font.leading();
            let attributes = CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kCTFontAttributeName,
                    kCTForegroundColorFromContextAttributeName,
                ],
                &[font.as_ref(), CFBoolean::new(true).as_ref()],
            );
            let string = CFAttributedString::new(
                None,
                Some(&CFString::from_str(text)),
                Some(attributes.as_opaque()),
            )
            .expect("attributed string");
            let line = CTLine::with_attributed_string(&string);
            let width = line.typographic_bounds(null_mut(), null_mut(), null_mut());
            Self {
                line,
                ascent,
                size: Size { width, height },
            }
        }
    }
}

pub fn cg_color(color: Color) -> CFRetained<CGColor> {
    let unit = |channel: u8| f64::from(channel) / 255.0;
    CGColor::new_srgb(unit(color.r), unit(color.g), unit(color.b), unit(color.a))
}

fn srgb() -> Option<CFRetained<CGColorSpace>> {
    CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
}

/// Shares the pixels of `image`. `None` for an empty image.
pub fn cg_image(image: &Image) -> Option<CFRetained<CGImage>> {
    unsafe extern "C-unwind" fn release(info: *mut c_void, _: NonNull<c_void>, _: usize) {
        drop(unsafe { Arc::from_raw(info.cast_const().cast::<Vec<u8>>()) });
    }
    if image.pixels.is_empty() {
        return None;
    }
    let (width, height) = (image.size.width as usize, image.size.height as usize);
    let pixels = Arc::clone(&image.pixels);
    let (data, length) = (pixels.as_ptr().cast(), pixels.len());
    let info = Arc::into_raw(pixels).cast_mut().cast();
    // The provider owns one reference to the immutable pixels until `release`.
    unsafe {
        let provider = CGDataProvider::with_data(info, data, length, Some(release))?;
        CGImage::new(
            width,
            height,
            8,
            32,
            width * 4,
            srgb().as_deref(),
            CGBitmapInfo(BGRA),
            Some(&provider),
            null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

/// Paints into a transparent sRGB bitmap. `None` when it is empty or does not fit in memory.
pub fn render(size: PixelSize, paint: impl FnOnce(&mut CgCanvas)) -> Option<CFRetained<CGImage>> {
    let (width, height) = (size.width as usize, size.height as usize);
    let context =
        unsafe { CGBitmapContextCreate(null_mut(), width, height, 8, 0, srgb().as_deref(), BGRA) }?;
    CGContext::translate_ctm(Some(&context), 0.0, f64::from(size.height));
    CGContext::scale_ctm(Some(&context), 1.0, -1.0);
    paint(&mut CgCanvas::new(&context));
    CGBitmapContextCreateImage(Some(&context))
}

/// `scale`: pixels per point; applications paste the image at its size in points.
pub fn png(image: &CGImage, scale: f64) -> Option<Vec<u8>> {
    let resolution = CFNumber::new_f64(72.0 * scale);
    let keys = unsafe { [kCGImagePropertyDPIWidth, kCGImagePropertyDPIHeight] };
    let properties = CFDictionary::from_slices(&keys, &[&*resolution, &*resolution]);
    encoded(image, "public.png", properties.as_opaque())
}

/// Not compressed: that takes 100 ms more for a screen, and the clipboard waits.
pub fn tiff(image: &CGImage, scale: f64) -> Option<Vec<u8>> {
    let resolution = CFNumber::new_f64(72.0 * scale);
    let keys = unsafe { [kCGImagePropertyDPIWidth, kCGImagePropertyDPIHeight] };
    let properties = CFDictionary::from_slices(&keys, &[&*resolution, &*resolution]);
    encoded(image, "public.tiff", properties.as_opaque())
}

pub fn jpeg(image: &CGImage) -> Option<Vec<u8>> {
    let quality = CFNumber::new_f64(0.8);
    let keys = unsafe { [kCGImageDestinationLossyCompressionQuality] };
    let properties = CFDictionary::from_slices(&keys, &[&*quality]);
    encoded(image, "public.jpeg", properties.as_opaque())
}

fn encoded(image: &CGImage, kind: &'static str, properties: &CFDictionary) -> Option<Vec<u8>> {
    let data = growing_data()?;
    unsafe {
        let kind = CFString::from_static_str(kind);
        let destination = CGImageDestination::with_data(&data, &kind, 1, None)?;
        destination.add_image(image, Some(properties));
        destination.finalize().then(|| data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use papershot_core::document::{Annotation, Document, Shape, Source, Style};

    #[test]
    fn a_faded_mark_is_not_darker_where_its_parts_overlap() {
        let p = Point::new;
        let label = Shape::Label {
            at: p(30.0, 60.0),
            text: "Way".into(),
            pointer: Some(p(150.0, 20.0)),
        };
        let crossing = [
            p(20.0, 20.0),
            p(160.0, 130.0),
            p(160.0, 20.0),
            p(20.0, 130.0),
        ];
        let shapes = [
            Shape::Pen {
                points: crossing.to_vec(),
            },
            Shape::Step {
                center: p(80.0, 80.0),
            },
            label,
        ];
        let size = PixelSize {
            width: 200,
            height: 160,
        };
        let painted = |shape: &Shape, opacity| {
            let style = Style {
                color: Color::BLACK,
                width: 8.0,
                dashed: false,
                opacity,
            };
            let mark = Annotation {
                shape: shape.clone(),
                style,
                cut: false,
            };
            let document = Document {
                annotations: vec![mark],
                ..Document::default()
            };
            let mut source = Source::new(Image::new(size, vec![128; 200 * 160 * 4]));
            let image = render(size, |canvas| document.paint_output(canvas, &mut source)).unwrap();
            let data = CGDataProvider::data(CGImage::data_provider(Some(&image)).as_deref());
            data.unwrap().to_vec()
        };
        for shape in &shapes {
            let (full, half) = (painted(shape, 100), painted(shape, 50));
            assert!(full.contains(&0), "{shape:?} is not painted");
            for (full, half) in full.iter().zip(&half) {
                let expected = (128 + i32::from(*full)) / 2;
                assert!((i32::from(*half) - expected).abs() <= 2, "{shape:?}");
            }
        }
    }

    #[test]
    fn a_line_on_whole_points_is_one_sharp_pixel_in_a_smaller_output() {
        for part in [2, 3] {
            let side = |cells: u32| PixelSize {
                width: cells,
                height: cells,
            };
            let (output, full) = (side(16), side(16 * part));
            let dark = |x: u32| x % 6 == 2;
            let row = (0..full.width).flat_map(|x| match dark(x / part) {
                true => [0, 0, 0, 255],
                false => [255; 4],
            });
            let row: Vec<u8> = row.collect();
            let mut source = Source::new(Image::new(full, row.repeat(full.height as usize)));
            let document = Document {
                output_size: Some(output),
                ..Document::default()
            };
            let image = render(output, |canvas| document.paint_output(canvas, &mut source));
            let image = image.unwrap();
            let data = CGDataProvider::data(CGImage::data_provider(Some(&image)).as_deref());
            let data = data.unwrap().to_vec();
            for line in data.chunks_exact(CGImage::bytes_per_row(Some(&image))) {
                let blue: Vec<u8> = (0..16).map(|x| line[x * 4]).collect();
                let wanted: Vec<u8> = (0..16).map(|x| if dark(x) { 0 } else { 255 }).collect();
                assert_eq!(blue, wanted, "1/{part}");
            }
        }
    }
}
