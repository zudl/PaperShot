use std::io::{Error, Result};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use papershot_core::canvas::Image;
use papershot_core::geometry::{PixelRect, PixelSize};
use papershot_core::recorder::{MIN_SIDE, Plan};
use papershot_core::settings::Recording;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, GraphicsCaptureItem};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::core::{IInspectable, Interface, factory};
use windows_numerics::Vector2;

use crate::canvas::target_properties;
use crate::capture::{CaptureSession, read_rows};

pub(super) struct Frames {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub size: PixelSize,
    pub plan: Plan,
    pub texture: ID3D11Texture2D,
    clicks: Option<Clicks>,
    readback: Option<(ID3D11Texture2D, Image)>,
    crop: D3D11_BOX,
    /// From the first picture on.
    capture: Option<CaptureSession>,
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    closed_token: i64,
    display_size: windows::Graphics::SizeInt32,
    cursor: bool,
}

impl Frames {
    pub fn new(area: PixelRect, settings: &Recording, press: Pressed) -> Result<Self> {
        unsafe {
            let rect = RECT {
                left: area.x,
                top: area.y,
                right: area
                    .x
                    .checked_add(i32::try_from(area.width).map_err(Error::other)?)
                    .ok_or_else(|| Error::other("Invalid recording area"))?,
                bottom: area
                    .y
                    .checked_add(i32::try_from(area.height).map_err(Error::other)?)
                    .ok_or_else(|| Error::other("Invalid recording area"))?,
            };
            if area.width < MIN_SIDE || area.height < MIN_SIDE {
                return Err(Error::other("Recording area is too small"));
            }
            let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
            let displays = CreateDXGIFactory1::<IDXGIFactory1>().map_err(Error::other)?;
            for index in 0.. {
                let adapter = match displays.EnumAdapters1(index) {
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    result => result.map_err(Error::other)?,
                };
                for index in 0.. {
                    let output = match adapter.EnumOutputs(index) {
                        Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                        result => result.map_err(Error::other)?,
                    };
                    let display = output.GetDesc().map_err(Error::other)?;
                    if display.Monitor != monitor || !display.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let bounds = display.DesktopCoordinates;
                    if rect.left < bounds.left
                        || rect.top < bounds.top
                        || rect.right > bounds.right
                        || rect.bottom > bounds.bottom
                    {
                        return Err(Error::other("Recording area must fit one display"));
                    }
                    let (mut x, mut y) = (96, 96);
                    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y)
                        .map_err(Error::other)?;
                    let density = f64::from(x) / 96.0;
                    let plan = Plan::new(area, density, settings);
                    let left = (rect.left - bounds.left) as u32;
                    let top = (rect.top - bounds.top) as u32;
                    let crop = D3D11_BOX {
                        left,
                        top,
                        right: left + plan.area.width,
                        bottom: top + plan.area.height,
                        front: 0,
                        back: 1,
                    };
                    let mut frames =
                        Self::open(&adapter, monitor, bounds, crop, plan, settings.cursor)
                            .map_err(Error::other)?;
                    if settings.click_highlight {
                        let origin = POINT {
                            x: area.x,
                            y: area.y,
                        };
                        frames.clicks = Some(
                            Clicks::new(&frames, press, origin, density).map_err(Error::other)?,
                        );
                    }
                    return Ok(frames);
                }
            }
            Err(Error::other("Recording display unavailable"))
        }
    }

    fn open(
        adapter: &IDXGIAdapter1,
        monitor: windows::Win32::Graphics::Gdi::HMONITOR,
        bounds: RECT,
        crop: D3D11_BOX,
        plan: Plan,
        cursor: bool,
    ) -> windows::core::Result<Self> {
        unsafe {
            let size = plan.area.size();
            let mut device = None;
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device = device.ok_or(windows::Win32::Foundation::E_UNEXPECTED)?;
            let _ = device
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
            let context = device.GetImmediateContext()?;
            let texture = texture(
                &device,
                size,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET.0 as u32,
                0,
            )?;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item = interop.CreateForMonitor::<GraphicsCaptureItem>(monitor)?;
            let display_size = item.Size()?;
            if display_size.Width != bounds.right - bounds.left
                || display_size.Height != bounds.bottom - bounds.top
            {
                return Err(windows::core::Error::new(
                    windows::Win32::Foundation::E_FAIL,
                    "Recording display changed size",
                ));
            }
            let closed = Arc::new(AtomicBool::new(false));
            let signal = Arc::clone(&closed);
            let closed_token =
                item.Closed(&TypedEventHandler::<_, IInspectable>::new(move |_, _| {
                    signal.store(true, Ordering::Release);
                    Ok(())
                }))?;
            Ok(Self {
                device,
                context,
                size,
                plan,
                texture,
                clicks: None,
                readback: None,
                crop,
                capture: None,
                item,
                closed,
                closed_token,
                display_size,
                cursor,
            })
        }
    }

    /// Starts the capture. Its pictures have to be taken from then on: with two waiting it drops all
    /// later ones.
    pub fn first(&mut self) -> Result<()> {
        let capture = CaptureSession::start(
            &self.device,
            &self.item,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            self.display_size,
            2,
            self.cursor,
        )
        .map_err(Error::other)?;
        let ready = capture.ready.recv_timeout(Duration::from_secs(2));
        ready.map_err(Error::other)?;
        self.capture = Some(capture);
        let frame = self.capture()?;
        if self.update(frame, Instant::now())? {
            Ok(())
        } else {
            Err(Error::other("No initial capture frame"))
        }
    }

    /// `true`: the picture has changed.
    pub fn update(&mut self, frame: Option<Direct3D11CaptureFrame>, now: Instant) -> Result<bool> {
        let fresh = frame.is_some();
        if let Some(frame) = frame {
            self.copy(frame)?;
        }
        let Some(clicks) = &mut self.clicks else {
            return Ok(fresh);
        };
        clicks
            .draw(&self.context, &self.texture, fresh, now)
            .map_err(Error::other)
    }

    pub fn capture(&self) -> Result<Option<Direct3D11CaptureFrame>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::other("Recording display disconnected"));
        }
        let Some(capture) = &self.capture else {
            return Ok(None);
        };
        let mut latest = None;
        for _ in 0..2 {
            let frame = match capture.pool.TryGetNextFrame() {
                Ok(frame) => frame,
                Err(error) if error.code() == windows::core::Error::empty().code() => break,
                Err(error) => return Err(Error::other(error)),
            };
            latest = Some(frame);
        }
        Ok(latest)
    }

    fn copy(&self, frame: Direct3D11CaptureFrame) -> Result<()> {
        let size = frame.ContentSize().map_err(Error::other)?;
        if size.Width != self.display_size.Width || size.Height != self.display_size.Height {
            return Err(Error::other("Recording display changed size"));
        }
        unsafe {
            let surface: ID3D11Texture2D = frame
                .Surface()
                .map_err(Error::other)?
                .cast::<IDirect3DDxgiInterfaceAccess>()
                .map_err(Error::other)?
                .GetInterface()
                .map_err(Error::other)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            surface.GetDesc(&mut desc);
            if self.crop.right > desc.Width || self.crop.bottom > desc.Height {
                return Err(Error::other("Recording crop exceeds the display texture"));
            }
            let to = self
                .clicks
                .as_ref()
                .map_or(&self.texture, |clicks| &clicks.clean);
            self.context
                .CopySubresourceRegion(to, 0, 0, 0, 0, &surface, 0, Some(&self.crop));
        }
        frame.Close().map_err(Error::other)
    }

    pub fn image(&mut self) -> Result<&Image> {
        let stride = self.size.width as usize * 4;
        if self.readback.is_none() {
            let staging = texture(
                &self.device,
                self.size,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )
            .map_err(Error::other)?;
            let image = Image::new(self.size, vec![0; stride * self.size.height as usize]);
            self.readback = Some((staging, image));
        }
        let (staging, image) = self.readback.as_mut().unwrap();
        unsafe { self.context.CopyResource(&*staging, &self.texture) };
        read_rows(
            &self.context,
            staging,
            self.size,
            None,
            Arc::make_mut(&mut image.pixels).as_mut_slice(),
        )
        .map_err(Error::other)?;
        Ok(image)
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed_token);
    }
}

/// Longer than a frame: a click between two of them is in the next one.
const CLICK: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
pub(crate) struct Press {
    /// On the desktop.
    pub at: POINT,
    pub since: Instant,
    pub held: bool,
}

pub(crate) type Pressed = Arc<Mutex<Option<Press>>>;

/// Marks where a mouse button is pressed. The system draws no such marks, and sends no picture for
/// a click on a still screen.
struct Clicks {
    clean: ID3D11Texture2D,
    target: ID2D1RenderTarget,
    fill: ID2D1SolidColorBrush,
    line: ID2D1SolidColorBrush,
    /// Of the area on the desktop.
    origin: POINT,
    density: f32,
    press: Pressed,
    shown: Option<Vector2>,
}

impl Clicks {
    fn new(
        frames: &Frames,
        press: Pressed,
        origin: POINT,
        density: f64,
    ) -> windows::core::Result<Self> {
        let clean = texture(
            &frames.device,
            frames.size,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_USAGE_DEFAULT,
            0,
            0,
        )?;
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let surface: IDXGISurface = frames.texture.cast()?;
            let target = factory.CreateDxgiSurfaceRenderTarget(&surface, &target_properties())?;
            let brush = |a| {
                let yellow = D2D1_COLOR_F {
                    r: 1.0,
                    g: 0.8,
                    b: 0.0,
                    a,
                };
                target.CreateSolidColorBrush(&yellow, None)
            };
            Ok(Self {
                clean,
                fill: brush(0.35)?,
                line: brush(0.9)?,
                target,
                origin,
                density: density as f32,
                press,
                shown: None,
            })
        }
    }

    fn draw(
        &mut self,
        context: &ID3D11DeviceContext,
        picture: &ID3D11Texture2D,
        fresh: bool,
        now: Instant,
    ) -> windows::core::Result<bool> {
        let press = *self.press.lock().unwrap();
        let mark = press
            .filter(|press| press.since <= now && (press.held || now - press.since < CLICK))
            .map(|press| Vector2 {
                x: (press.at.x - self.origin.x) as f32,
                y: (press.at.y - self.origin.y) as f32,
            });
        if !fresh && mark == self.shown {
            return Ok(false);
        }
        self.shown = mark;
        unsafe {
            context.CopyResource(picture, &self.clean);
            if let Some(point) = mark {
                let radius = 18.0 * self.density;
                let circle = D2D1_ELLIPSE {
                    point,
                    radiusX: radius,
                    radiusY: radius,
                };
                self.target.BeginDraw();
                self.target.FillEllipse(&circle, &self.fill);
                self.target
                    .DrawEllipse(&circle, &self.line, 2.0 * self.density, None);
                self.target.EndDraw(None, None)?;
            }
        }
        Ok(true)
    }
}

pub(super) fn texture(
    device: &ID3D11Device,
    size: PixelSize,
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.width,
        Height: size.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut result = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut result))? };
    result.ok_or(windows::Win32::Foundation::E_UNEXPECTED.into())
}
