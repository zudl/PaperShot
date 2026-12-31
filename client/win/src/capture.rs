pub(crate) mod window;

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

use papershot_core::canvas::Image;
use papershot_core::geometry::{PixelRect, PixelSize};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{E_FAIL, E_UNEXPECTED, ERROR_TIMEOUT, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
use windows::core::{Error, IInspectable, Interface, Result, factory};

pub struct Capture {
    pub(crate) monitor: HMONITOR,
    pub(crate) device: ID3D11Device,
    /// `image` on `device`, unless its pixels were converted.
    pub(crate) texture: Option<ID3D11Texture2D>,
    pub bounds: PixelRect,
    pub image: Image,
}

/// From every picture of the screen, also those of others.
pub fn exclude_window(window: HWND) -> Result<()> {
    unsafe { SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) }
}

/// What was closed or hidden before is not on the screen any more.
pub(crate) fn settle() {
    let _ = unsafe { DwmFlush() };
}

/// Call with COM initialized.
pub fn monitors() -> Result<Vec<Capture>> {
    frames(None)
}

pub(crate) fn frames(monitor: Option<HMONITOR>) -> Result<Vec<Capture>> {
    let result = take(monitor);
    if result.is_err() {
        forget_monitors();
    }
    result
}

fn take(monitor: Option<HMONITOR>) -> Result<Vec<Capture>> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let displays = unsafe { CreateDXGIFactory1::<IDXGIFactory1>()? };
    let mut pending = Vec::new();
    unsafe {
        for index in 0.. {
            let adapter = match displays.EnumAdapters1(index) {
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                result => result?,
            };
            let mut device = None;
            for index in 0.. {
                let output = match adapter.EnumOutputs(index) {
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    result => result?,
                };
                let desc = output.cast::<IDXGIOutput6>()?.GetDesc1()?;
                if !desc.AttachedToDesktop.as_bool()
                    || monitor.is_some_and(|wanted| wanted != desc.Monitor)
                {
                    continue;
                }
                if device.is_none() {
                    device = Some(self::device(Some(&*adapter))?);
                }
                let device = device.as_ref().ok_or(E_UNEXPECTED)?;
                let item = item_of(&interop, desc.Monitor)?;
                pending.push(Pending::start(device, item, desc)?);
            }
        }
    }
    if pending.is_empty() {
        return Err(Error::new(E_FAIL, "No attached display"));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    pending
        .into_iter()
        .map(|capture| capture.read(deadline))
        .collect()
}

thread_local! {
    /// Creating one takes a third of the time from the hotkey to the overlay. Until `forget_monitors`.
    static ITEMS: RefCell<Vec<(HMONITOR, GraphicsCaptureItem)>> = const { RefCell::new(Vec::new()) };
}

/// For when the displays change: an item of a display that was away captures nothing.
pub(crate) fn forget_monitors() {
    ITEMS.take();
}

fn item_of(
    interop: &IGraphicsCaptureItemInterop,
    monitor: HMONITOR,
) -> Result<GraphicsCaptureItem> {
    ITEMS.with_borrow_mut(|items| {
        if let Some((_, item)) = items.iter().find(|(known, _)| *known == monitor) {
            return Ok(item.clone());
        }
        let item = unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(monitor)? };
        items.push((monitor, item.clone()));
        Ok(item)
    })
}

/// `None`: the default adapter.
pub(crate) fn device(adapter: Option<&IDXGIAdapter>) -> Result<ID3D11Device> {
    let kind = if adapter.is_some() {
        D3D_DRIVER_TYPE_UNKNOWN
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            adapter,
            kind,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    device.ok_or(E_UNEXPECTED.into())
}

struct Pending {
    device: ID3D11Device,
    capture: CaptureSession,
    output: DXGI_OUTPUT_DESC1,
    white: Option<f32>,
}

impl Pending {
    fn start(
        device: &ID3D11Device,
        item: GraphicsCaptureItem,
        output: DXGI_OUTPUT_DESC1,
    ) -> Result<Self> {
        let white = (output.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
            .then(|| sdr_white(&output.DeviceName));
        let format = if white.is_some() {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };
        let capture = CaptureSession::start(device, &item, format, item.Size()?, 1, false)?;
        Ok(Self {
            device: device.clone(),
            capture,
            output,
            white,
        })
    }

    fn read(self, deadline: Instant) -> Result<Capture> {
        self.capture
            .ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| Error::new(ERROR_TIMEOUT.to_hresult(), "Display capture timed out"))?;
        let frame = self.capture.pool.TryGetNextFrame()?;
        let source: ID3D11Texture2D = unsafe {
            frame
                .Surface()?
                .cast::<IDirect3DDxgiInterfaceAccess>()?
                .GetInterface()?
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        let content = frame.ContentSize()?;
        if content.Width <= 0
            || content.Height <= 0
            || content.Width as u32 > desc.Width
            || content.Height as u32 > desc.Height
        {
            return Err(Error::new(E_FAIL, "Display changed during capture"));
        }
        let size = PixelSize {
            width: content.Width as u32,
            height: content.Height as u32,
        };
        let context = unsafe { self.device.GetImmediateContext()? };
        let mut texture = None;
        if self.white.is_none() && (desc.Width, desc.Height) == (size.width, size.height) {
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = 0;
            unsafe {
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut texture))?;
                context.CopyResource(texture.as_ref().ok_or(E_UNEXPECTED)?, &source);
            }
        }
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut staging))?
        };
        let staging = staging.ok_or(E_UNEXPECTED)?;
        let mut pixels = vec![0; size.width as usize * size.height as usize * 4];
        unsafe { context.CopyResource(&staging, &source) };
        read_rows(&context, &staging, size, self.white, &mut pixels)?;
        frame.Close()?;
        let bounds = self.output.DesktopCoordinates;
        Ok(Capture {
            monitor: self.output.Monitor,
            device: self.device,
            texture,
            bounds: PixelRect {
                x: bounds.left,
                y: bounds.top,
                width: size.width,
                height: size.height,
            },
            image: Image::new(size, pixels),
        })
    }
}

pub(crate) struct CaptureSession {
    pub pool: Direct3D11CaptureFramePool,
    pub ready: Receiver<()>,
    session: GraphicsCaptureSession,
    listener: i64,
}

impl CaptureSession {
    pub fn start(
        device: &ID3D11Device,
        item: &GraphicsCaptureItem,
        format: DirectXPixelFormat,
        size: windows::Graphics::SizeInt32,
        buffers: i32,
        cursor: bool,
    ) -> Result<Self> {
        let dxgi = device.cast::<IDXGIDevice>()?;
        let winrt =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast::<IDirect3DDevice>()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, format, buffers, size)?;
        let session = pool.CreateCaptureSession(item)?;
        let (sender, ready) = sync_channel(1);
        let listener =
            pool.FrameArrived(&TypedEventHandler::<_, IInspectable>::new(move |_, _| {
                let _ = sender.try_send(());
                Ok(())
            }))?;
        let capture = Self {
            pool,
            ready,
            session,
            listener,
        };
        let _ = capture.session.SetIsBorderRequired(false);
        capture.session.SetIsCursorCaptureEnabled(cursor)?;
        capture.session.StartCapture()?;
        Ok(capture)
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.listener);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

pub(crate) fn read_rows(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    size: PixelSize,
    white: Option<f32>,
    pixels: &mut [u8],
) -> Result<()> {
    let stride = size.width as usize * 4;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        for (y, dest) in pixels.chunks_exact_mut(stride).enumerate() {
            let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
            if let Some(white) = white {
                let row = std::slice::from_raw_parts(row.cast::<u16>(), stride);
                for (&[r, g, b, _], pixel) in row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dest.as_chunks_mut::<4>().0)
                {
                    *pixel = tone_map([b, g, r], white);
                }
            } else {
                dest.copy_from_slice(std::slice::from_raw_parts(row, stride));
                for pixel in dest.as_chunks_mut::<4>().0 {
                    pixel[3] = 255;
                }
            }
        }
        context.Unmap(staging, 0);
    }
    Ok(())
}

fn sdr_white(device_name: &[u16; 32]) -> f32 {
    unsafe {
        let (mut path_count, mut mode_count) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count).0
            != 0
        {
            return 1.0;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
        .0 != 0
        {
            return 1.0;
        }
        for path in &paths[..path_count as usize] {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0
                || &source.viewGdiDeviceName != device_name
            {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel != 0 {
                // scRGB 1.0 is 80 nits. Windows reports SDR white in thousandths of that.
                return white.SDRWhiteLevel as f32 / 1000.0;
            }
        }
    }
    1.0
}

fn tone_map(bgr: [u16; 3], white: f32) -> [u8; 4] {
    static LINEAR: OnceLock<[f32; 0x7c00]> = OnceLock::new();
    static SRGB: OnceLock<[u8; 4097]> = OnceLock::new();
    let linear = LINEAR.get_or_init(|| {
        std::array::from_fn(|half| {
            let exponent = half >> 10;
            let mantissa = (half & 1023) as f32;
            if exponent == 0 {
                mantissa / 16_777_216.0
            } else {
                f32::from_bits(((exponent as u32 + 112) << 23) | ((half as u32 & 1023) << 13))
            }
        })
    });
    let srgb = SRGB.get_or_init(|| {
        std::array::from_fn(|index| {
            let x = index as f32 / 4096.0;
            let y = if x <= 0.003_130_8 {
                12.92 * x
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            };
            (y * 255.0).round() as u8
        })
    });
    let [b, g, r] = bgr.map(|bits| linear.get(bits as usize).copied().unwrap_or_default() / white);
    let encode = |x: f32| srgb[(x.min(1.0) * 4096.0).round() as usize];
    [encode(b), encode(g), encode(r), 255]
}
