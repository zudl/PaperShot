use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::null;
use std::sync::Arc;

use papershot_core::canvas::{
    Canvas, Color, Font, Image, Outline, Path, Sampling, Segment, Stroke, TextMeasure,
};
use papershot_core::geometry::{PixelSize, Point, Rect, Size, Transform};
use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, PROPBAG2};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, STATFLAG_NONAME, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BOOL, Error, GUID, IUnknown, Interface, PWSTR, Ref, Result, implement, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::capture;

const PIXEL_FORMAT: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
};

pub struct Drawing {
    pub(crate) d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    metrics: [DWRITE_FONT_METRICS; 2],
    solid: ID2D1StrokeStyle,
    device: RefCell<Option<ID3D11Device>>,
}

impl Drawing {
    pub fn new() -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let solid = d2d.CreateStrokeStyle(&round_stroke(D2D1_DASH_STYLE_SOLID), None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut collection = None;
            dwrite.GetSystemFontCollection(&mut collection, false)?;
            let collection = collection.ok_or(E_UNEXPECTED)?;
            let mut family_index = 0;
            let mut exists = BOOL::default();
            collection.FindFamilyName(w!("Segoe UI"), &mut family_index, &mut exists)?;
            let family = collection.GetFontFamily(family_index)?;
            let mut metrics = [DWRITE_FONT_METRICS::default(); 2];
            for (metrics, weight) in metrics
                .iter_mut()
                .zip([DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_BOLD])
            {
                family
                    .GetFirstMatchingFont(
                        weight,
                        DWRITE_FONT_STRETCH_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                    )?
                    .GetMetrics(metrics);
            }
            Ok(Self {
                d2d,
                dwrite,
                metrics,
                solid,
                device: RefCell::default(),
            })
        }
    }

    /// One for all windows, another one after it is lost.
    pub(crate) fn device(&self) -> Result<ID3D11Device> {
        let mut device = self.device.borrow_mut();
        let kept = device.take();
        let kept = kept.filter(|kept| unsafe { kept.GetDeviceRemovedReason() }.is_ok());
        let kept = kept.map_or_else(|| capture::device(None), Ok)?;
        Ok(device.insert(kept).clone())
    }

    fn line(&self, text: &str, font: Font) -> Result<IDWriteTextLayout> {
        unsafe {
            let format = self.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                if font.bold {
                    DWRITE_FONT_WEIGHT_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font.size as f32,
                w!(""),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let metrics = self.metrics[usize::from(font.bold)];
            let unit = font.size as f32 / f32::from(metrics.designUnitsPerEm);
            let baseline = f32::from(metrics.ascent) * unit;
            let height =
                baseline + (f32::from(metrics.descent) + f32::from(metrics.lineGap)) * unit;
            format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, height, baseline)?;
            let text: Vec<u16> = text.encode_utf16().collect();
            self.dwrite.CreateTextLayout(&text, &format, 0.0, 0.0)
        }
    }

    fn geometry(&self, path: &Path) -> Result<ID2D1PathGeometry> {
        unsafe {
            let geometry = self.d2d.CreatePathGeometry()?;
            let sink = geometry.Open()?;
            sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
            let mut open = false;
            for segment in &path.0 {
                match *segment {
                    Segment::Move(at) => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        sink.BeginFigure(point(at), D2D1_FIGURE_BEGIN_FILLED);
                        open = true;
                    }
                    Segment::Line(at) if open => sink.AddLine(point(at)),
                    Segment::Cubic(a, b, end) if open => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: point(a),
                        point2: point(b),
                        point3: point(end),
                    }),
                    Segment::Close if open => {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        open = false;
                    }
                    _ => {}
                }
            }
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close()?;
            Ok(geometry)
        }
    }

    pub fn render(&self, size: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Result<Image> {
        unsafe {
            let factory = imaging()?;
            let bitmap = factory.CreateBitmap(
                size.width,
                size.height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let target = self
                .d2d
                .CreateWicBitmapRenderTarget(&bitmap, &target_properties())?;
            self.paint_with(&target, &mut Vec::new(), None, Some(factory), paint)?;
            let mut pixels = vec![0; size.width as usize * size.height as usize * 4];
            bitmap.CopyPixels(null(), size.width * 4, &mut pixels)?;
            Ok(Image::new(size, pixels))
        }
    }

    pub(crate) fn paint(
        &self,
        target: &ID2D1RenderTarget,
        bitmaps: &mut Vec<CachedBitmap>,
        ground: Option<Color>,
        paint: impl FnOnce(&mut dyn Canvas),
    ) -> Result<()> {
        self.paint_with(target, bitmaps, ground, None, paint)
    }

    /// `imaging` scales the images better than the target, but slowly.
    fn paint_with(
        &self,
        target: &ID2D1RenderTarget,
        bitmaps: &mut Vec<CachedBitmap>,
        ground: Option<Color>,
        imaging: Option<IWICImagingFactory>,
        paint: impl FnOnce(&mut dyn Canvas),
    ) -> Result<()> {
        unsafe {
            let brush = target.CreateSolidColorBrush(&rgba(Color::BLACK), None)?;
            let mut canvas = D2dCanvas {
                drawing: self,
                target,
                brush,
                bitmaps,
                error: None,
                clips: 0,
                saved: Vec::new(),
                matrix: Matrix3x2::identity(),
                imaging,
            };
            target.BeginDraw();
            target.SetTransform(&canvas.matrix);
            let ground = ground.map(rgba);
            target.Clear(ground.as_ref().map(std::ptr::from_ref));
            paint(&mut canvas);
            canvas.pop_to(0);
            let result = target.EndDraw(None, None);
            canvas
                .bitmaps
                .retain_mut(|entry| std::mem::take(&mut entry.used));
            canvas.error.map_or(result, Err)
        }
    }
}

impl TextMeasure for Drawing {
    fn measure(&self, text: &str, font: Font) -> Size {
        self.line(text, font)
            .and_then(|line| unsafe {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                line.GetMetrics(&mut metrics)?;
                Ok(Size {
                    width: metrics.widthIncludingTrailingWhitespace.into(),
                    height: metrics.height.into(),
                })
            })
            .unwrap_or_default()
    }

    fn ink(&self, text: &str, font: Font) -> Rect {
        self.line(text, font)
            .and_then(|line| unsafe {
                // Over the box of the layout, which has no size.
                let over = line.GetOverhangMetrics()?;
                let [left, top] = [-over.left, -over.top].map(f64::from);
                let [right, bottom] = [over.right, over.bottom].map(f64::from);
                Ok(Rect::new(left, top, right - left, bottom - top))
            })
            .unwrap_or_default()
    }
}

pub(crate) fn target_properties() -> D2D1_RENDER_TARGET_PROPERTIES {
    D2D1_RENDER_TARGET_PROPERTIES {
        pixelFormat: PIXEL_FORMAT,
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    }
}

pub(crate) struct CachedBitmap {
    image: Image,
    bitmap: ID2D1Bitmap,
    used: bool,
}

impl CachedBitmap {
    pub fn shared(
        target: &ID2D1RenderTarget,
        image: &Image,
        texture: &ID3D11Texture2D,
    ) -> Result<Self> {
        let surface: IDXGISurface = texture.cast()?;
        let mut properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: PIXEL_FORMAT,
            dpiX: 96.0,
            dpiY: 96.0,
        };
        properties.pixelFormat.alphaMode = D2D1_ALPHA_MODE_IGNORE;
        let mut bitmap = None;
        unsafe {
            target.CreateSharedBitmap(
                &IDXGISurface::IID,
                surface.as_raw(),
                Some(&properties),
                &mut bitmap,
            )?;
        }
        Ok(Self {
            image: image.clone(),
            bitmap: bitmap.ok_or(E_UNEXPECTED)?,
            used: false,
        })
    }
}

struct D2dCanvas<'a> {
    drawing: &'a Drawing,
    target: &'a ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    bitmaps: &'a mut Vec<CachedBitmap>,
    matrix: Matrix3x2,
    clips: usize,
    saved: Vec<(Matrix3x2, usize)>,
    error: Option<Error>,
    imaging: Option<IWICImagingFactory>,
}

impl D2dCanvas<'_> {
    fn draw(&mut self, f: impl FnOnce(&mut Self) -> Result<()>) {
        if self.error.is_none() {
            self.error = f(self).err();
        }
    }

    /// `None`: the target does it as well.
    unsafe fn scaled(&self, image: &Image, to: Rect) -> Result<Option<ID2D1Bitmap>> {
        let side = |length: f64, scale: f32| ((length * f64::from(scale)).round() as u32).max(1);
        let width = side(to.width, self.matrix.m11);
        let height = side(to.height, self.matrix.m22);
        let size = PixelSize { width, height };
        let Some(factory) = self.imaging.as_ref().filter(|_| size != image.size) else {
            return Ok(None);
        };
        unsafe {
            let bitmap = factory.CreateBitmapFromMemory(
                image.size.width,
                image.size.height,
                &GUID_WICPixelFormat32bppPBGRA,
                image.size.width * 4,
                &image.pixels,
            )?;
            let scaler = factory.CreateBitmapScaler()?;
            let mode = WICBitmapInterpolationModeHighQualityCubic;
            scaler.Initialize(&bitmap, width, height, mode)?;
            self.target
                .CreateBitmapFromWicBitmap(&scaler, None)
                .map(Some)
        }
    }

    fn pop_to(&mut self, count: usize) {
        while self.clips > count {
            unsafe { self.target.PopLayer() };
            self.clips -= 1;
        }
    }
}

impl TextMeasure for D2dCanvas<'_> {
    fn measure(&self, text: &str, font: Font) -> Size {
        self.drawing.measure(text, font)
    }

    fn ink(&self, text: &str, font: Font) -> Rect {
        self.drawing.ink(text, font)
    }
}

impl Canvas for D2dCanvas<'_> {
    fn fill(&mut self, path: &Path, color: Color) {
        self.draw(|s| unsafe {
            s.brush.SetColor(&rgba(color));
            s.target
                .FillGeometry(&s.drawing.geometry(path)?, &s.brush, None);
            Ok(())
        });
    }

    fn stroke(&mut self, path: &Path, stroke: Stroke, color: Color) {
        if stroke.width <= 0.0 {
            return;
        }
        self.draw(|s| unsafe {
            let style = if let Some(dash) = stroke.dash {
                // D2D takes dash lengths in units of the stroke width.
                let dash = dash.map(|length| (length / stroke.width) as f32);
                s.drawing
                    .d2d
                    .CreateStrokeStyle(&round_stroke(D2D1_DASH_STYLE_CUSTOM), Some(&dash))?
            } else {
                s.drawing.solid.clone()
            };
            s.brush.SetColor(&rgba(color));
            s.target.DrawGeometry(
                &s.drawing.geometry(path)?,
                &s.brush,
                stroke.width as f32,
                &style,
            );
            Ok(())
        });
    }

    fn image(&mut self, image: &Image, to: Rect, sampling: Sampling) {
        if image.pixels.is_empty() {
            return;
        }
        self.draw(|s| unsafe {
            if sampling == Sampling::Smooth
                && let Some(bitmap) = s.scaled(image, to)?
            {
                let linear = D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;
                s.target
                    .DrawBitmap(&bitmap, Some(&rect(to)), 1.0, linear, None);
                return Ok(());
            }
            let entry = if let Some(index) = s.bitmaps.iter().position(|cached| {
                Arc::ptr_eq(&cached.image.pixels, &image.pixels) && cached.image.size == image.size
            }) {
                &mut s.bitmaps[index]
            } else {
                let bitmap = s.target.CreateBitmap(
                    D2D_SIZE_U {
                        width: image.size.width,
                        height: image.size.height,
                    },
                    Some(image.pixels.as_ptr().cast()),
                    image.size.width * 4,
                    &D2D1_BITMAP_PROPERTIES {
                        pixelFormat: PIXEL_FORMAT,
                        dpiX: 96.0,
                        dpiY: 96.0,
                    },
                )?;
                s.bitmaps.push(CachedBitmap {
                    image: image.clone(),
                    bitmap,
                    used: false,
                });
                s.bitmaps.last_mut().expect("inserted bitmap")
            };
            entry.used = true;
            let sampling = match sampling {
                Sampling::Smooth => D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Sampling::Nearest => D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            };
            s.target
                .DrawBitmap(&entry.bitmap, Some(&rect(to)), 1.0, sampling, None);
            Ok(())
        });
    }

    fn text(&mut self, text: &str, font: Font, at: Point, color: Color, outline: Option<Outline>) {
        if text.is_empty() {
            return;
        }
        self.draw(|s| unsafe {
            let line = s.drawing.line(text, font)?;
            if let Some(outline) = outline.filter(|o| o.width > 0.0) {
                let renderer: IDWriteTextRenderer = Glyphs {
                    factory: s.drawing.d2d.clone(),
                    target: s.target.clone(),
                    solid: s.drawing.solid.clone(),
                    brush: s.brush.clone(),
                    color,
                    outline,
                }
                .into();
                line.Draw(None, &renderer, at.x as f32, at.y as f32)?;
            } else {
                s.brush.SetColor(&rgba(color));
                s.target
                    .DrawTextLayout(point(at), &line, &s.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            Ok(())
        });
    }

    fn clip(&mut self, path: &Path) {
        self.draw(|s| unsafe {
            let mask = s.drawing.geometry(path)?;
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: D2D_RECT_F {
                    left: f32::NEG_INFINITY,
                    top: f32::NEG_INFINITY,
                    right: f32::INFINITY,
                    bottom: f32::INFINITY,
                },
                geometricMask: std::mem::ManuallyDrop::new(Some(mask.into())),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                ..Default::default()
            };
            s.target.PushLayer(&params, None);
            drop(std::mem::ManuallyDrop::into_inner(params.geometricMask));
            s.clips += 1;
            Ok(())
        });
    }

    fn transform(&mut self, t: Transform) {
        self.matrix = Matrix3x2 {
            m11: t.scale_x as f32,
            m22: t.scale_y as f32,
            m31: t.dx as f32,
            m32: t.dy as f32,
            ..Matrix3x2::identity()
        } * self.matrix;
        unsafe { self.target.SetTransform(&self.matrix) };
    }

    fn turn(&mut self, at: Point) {
        self.matrix = Matrix3x2 {
            m11: 0.0,
            m12: 1.0,
            m21: -1.0,
            m22: 0.0,
            m31: at.x as f32,
            m32: at.y as f32,
        } * self.matrix;
        unsafe { self.target.SetTransform(&self.matrix) };
    }

    fn save(&mut self) {
        self.saved.push((self.matrix, self.clips));
    }

    fn restore(&mut self) {
        let (matrix, clips) = self.saved.pop().expect("unbalanced Canvas::restore");
        self.pop_to(clips);
        self.matrix = matrix;
        unsafe { self.target.SetTransform(&matrix) };
    }

    fn begin_group(&mut self, area: Rect, opacity: f64) {
        self.save();
        self.draw(|s| unsafe {
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: rect(area),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: opacity as f32,
                ..Default::default()
            };
            s.target.PushLayer(&params, None);
            s.clips += 1;
            Ok(())
        });
    }

    fn end_group(&mut self) {
        self.restore();
    }
}

#[implement(IDWriteTextRenderer)]
struct Glyphs {
    factory: ID2D1Factory,
    target: ID2D1RenderTarget,
    solid: ID2D1StrokeStyle,
    brush: ID2D1SolidColorBrush,
    color: Color,
    outline: Outline,
}

impl IDWritePixelSnapping_Impl for Glyphs_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const c_void) -> Result<BOOL> {
        Ok(true.into())
    }

    fn GetCurrentTransform(&self, _: *const c_void, transform: *mut DWRITE_MATRIX) -> Result<()> {
        unsafe {
            transform.write(DWRITE_MATRIX {
                m11: 1.0,
                m22: 1.0,
                ..Default::default()
            })
        };
        Ok(())
    }

    fn GetPixelsPerDip(&self, _: *const c_void) -> Result<f32> {
        Ok(1.0)
    }
}

impl IDWriteTextRenderer_Impl for Glyphs_Impl {
    fn DrawGlyphRun(
        &self,
        _: *const c_void,
        x: f32,
        y: f32,
        _: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        unsafe {
            let run = &*run;
            let geometry = self.factory.CreatePathGeometry()?;
            let sink = geometry.Open()?;
            run.fontFace
                .as_ref()
                .ok_or(E_UNEXPECTED)?
                .GetGlyphRunOutline(
                    run.fontEmSize,
                    run.glyphIndices,
                    Some(run.glyphAdvances),
                    Some(run.glyphOffsets),
                    run.glyphCount,
                    run.isSideways.as_bool(),
                    run.bidiLevel % 2 == 1,
                    &sink,
                )?;
            sink.Close()?;
            let expanded = self.factory.CreatePathGeometry()?;
            let sink = expanded.Open()?;
            geometry.Widen(
                self.outline.width as f32 * 2.0,
                &self.solid,
                None,
                0.1,
                &sink,
            )?;
            sink.Close()?;
            let outside = self.factory.CreatePathGeometry()?;
            let sink = outside.Open()?;
            expanded.CombineWithGeometry(&geometry, D2D1_COMBINE_MODE_EXCLUDE, None, 0.1, &sink)?;
            sink.Close()?;
            let shift = Matrix3x2 {
                m31: x,
                m32: y,
                ..Matrix3x2::identity()
            };
            let outside = self.factory.CreateTransformedGeometry(&outside, &shift)?;
            let glyphs = self.factory.CreateTransformedGeometry(&geometry, &shift)?;
            self.brush.SetColor(&rgba(self.outline.color));
            self.target.FillGeometry(&outside, &self.brush, None);
            self.brush.SetColor(&rgba(self.color));
            self.target.FillGeometry(&glyphs, &self.brush, None);
            Ok(())
        }
    }

    fn DrawUnderline(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_UNDERLINE,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }

    fn DrawStrikethrough(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_STRIKETHROUGH,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }

    fn DrawInlineObject(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: Ref<IDWriteInlineObject>,
        _: BOOL,
        _: BOOL,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }
}

fn point(p: Point) -> Vector2 {
    Vector2 {
        x: p.x as f32,
        y: p.y as f32,
    }
}

fn rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x as f32,
        top: r.y as f32,
        right: r.right() as f32,
        bottom: r.bottom() as f32,
    }
}

fn rgba(c: Color) -> D2D1_COLOR_F {
    let unit = |v| f32::from(v) / 255.0;
    D2D1_COLOR_F {
        r: unit(c.r),
        g: unit(c.g),
        b: unit(c.b),
        a: unit(c.a),
    }
}

fn round_stroke(dash_style: D2D1_DASH_STYLE) -> D2D1_STROKE_STYLE_PROPERTIES {
    D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 1.0,
        dashStyle: dash_style,
        dashOffset: 0.0,
    }
}

fn imaging() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

pub fn decode(bytes: &[u8]) -> Result<Image> {
    unsafe { pixels(&decoded(&imaging()?, bytes)?) }
}

/// Never enlarged.
pub(crate) fn decode_inside(bytes: &[u8], limit: PixelSize) -> Result<Image> {
    let factory = imaging()?;
    unsafe { inside(&factory, &decoded(&factory, bytes)?, limit) }
}

/// Never enlarged.
pub(crate) fn shrink(image: &Image, limit: PixelSize) -> Result<Image> {
    unsafe {
        let factory = imaging()?;
        let bitmap = factory.CreateBitmapFromMemory(
            image.size.width,
            image.size.height,
            &GUID_WICPixelFormat32bppPBGRA,
            image.size.width * 4,
            &image.pixels,
        )?;
        inside(&factory, &bitmap.cast()?, limit)
    }
}

unsafe fn decoded(factory: &IWICImagingFactory, bytes: &[u8]) -> Result<IWICBitmapSource> {
    unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder =
            factory.CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &decoder.GetFrame(0)?,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        converter.cast()
    }
}

unsafe fn inside(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    limit: PixelSize,
) -> Result<Image> {
    unsafe {
        let mut size = PixelSize::default();
        source.GetSize(&mut size.width, &mut size.height)?;
        let scale = (f64::from(limit.width) / f64::from(size.width))
            .min(f64::from(limit.height) / f64::from(size.height));
        if scale >= 1.0 {
            return pixels(source);
        }
        let side = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(
            source,
            side(size.width),
            side(size.height),
            WICBitmapInterpolationModeFant,
        )?;
        pixels(&scaler.cast()?)
    }
}

unsafe fn pixels(source: &IWICBitmapSource) -> Result<Image> {
    unsafe {
        let mut size = PixelSize::default();
        source.GetSize(&mut size.width, &mut size.height)?;
        let mut pixels = vec![0; size.width as usize * size.height as usize * 4];
        source.CopyPixels(null(), size.width * 4, &mut pixels)?;
        Ok(Image::new(size, pixels))
    }
}

pub fn png(image: &Image) -> Result<Vec<u8>> {
    encoded(
        image,
        &GUID_ContainerFormatPng,
        GUID_WICPixelFormat32bppBGRA,
    )
}

pub fn jpeg(image: &Image) -> Result<Vec<u8>> {
    encoded(
        image,
        &GUID_ContainerFormatJpeg,
        GUID_WICPixelFormat24bppBGR,
    )
}

fn encoded(image: &Image, container: &GUID, mut format: GUID) -> Result<Vec<u8>> {
    unsafe {
        let factory = imaging()?;
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = factory.CreateEncoder(container, null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut options = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or(E_UNEXPECTED)?;
        let options = options.filter(|_| *container == GUID_ContainerFormatJpeg);
        if let Some(options) = &options {
            let quality = PROPBAG2 {
                pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
                ..Default::default()
            };
            options.Write(1, &quality, &VARIANT::from(0.8_f32))?;
        }
        frame.Initialize(options.as_ref())?;
        let size = image.size;
        frame.SetSize(size.width, size.height)?;
        // Paint falls back to display DPI when a clipboard PNG has no density.
        frame.SetResolution(96.0, 96.0)?;
        frame.SetPixelFormat(&mut format)?;
        let bitmap = factory.CreateBitmapFromMemory(
            size.width,
            size.height,
            &GUID_WICPixelFormat32bppPBGRA,
            size.width * 4,
            &image.pixels,
        )?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &bitmap,
            &format,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        frame.WriteSource(&converter, null())?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut stat = Default::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        let mut data = vec![0; stat.cbSize as usize];
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut read = 0;
        stream
            .Read(data.as_mut_ptr().cast(), data.len() as u32, Some(&mut read))
            .ok()?;
        data.truncate(read as usize);
        Ok(data)
    }
}
