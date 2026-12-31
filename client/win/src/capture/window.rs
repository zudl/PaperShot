use std::time::{Duration, Instant};

use papershot_core::canvas::Image;
use papershot_core::geometry::{PixelRect, PixelSize};
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{E_FAIL, E_UNEXPECTED, ERROR_TIMEOUT, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Error, Interface, Result, factory};

use super::CaptureSession;

/// Logical: how far the shadow reaches, how far down it falls, and its strength.
const REACH: f64 = 36.0;
const FALL: f64 = 10.0;
const STRENGTH: u32 = 90;
/// Logical: of a corner, with its border.
const CORNER: f64 = 10.0;

struct Part {
    bounds: PixelRect,
    shadow: bool,
    pixels: Vec<u8>,
}

/// `device`: any; SDR only.
pub(crate) fn window(device: &ID3D11Device, window: HWND, scale: f64) -> Result<Image> {
    let deadline = Instant::now() + Duration::from_millis(500);
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    settle(window);
    let mut started = Vec::new();
    for part in family(window) {
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(part)? };
        let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        let session = CaptureSession::start(device, &item, format, item.Size()?, 1, false)?;
        started.push((part, session));
    }
    let parts = started
        .iter()
        .map(|(part, session)| read(device, *part, session, (deadline, scale)));
    Ok(compose(&parts.collect::<Result<Vec<_>>>()?, scale))
}

/// Until it has answered what was sent to it before, and that is on the screen.
fn settle(window: HWND) {
    unsafe {
        let (flags, limit) = (SMTO_ABORTIFHUNG, 100);
        SendMessageTimeoutW(window, WM_NULL, WPARAM(0), LPARAM(0), flags, limit, None);
        for _ in 0..2 {
            let _ = DwmFlush();
        }
    }
}

/// `window` and what it owns, back to front.
fn family(window: HWND) -> Vec<HWND> {
    unsafe extern "system" fn visit(window: HWND, context: LPARAM) -> BOOL {
        unsafe {
            let (root, found) = &mut *(context.0 as *mut (HWND, Vec<HWND>));
            let mut owner = window;
            while owner != *root {
                match GetWindow(owner, GW_OWNER) {
                    Ok(next) if !next.is_invalid() => owner = next,
                    _ => return true.into(),
                }
            }
            let mut cloaked = 0u32;
            let read = DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of_val(&cloaked) as u32,
            );
            let hidden = !IsWindowVisible(window).as_bool()
                || IsIconic(window).as_bool()
                || read.is_err()
                || cloaked != 0
                || bounds(window).is_ok_and(|bounds| bounds.width == 0 || bounds.height == 0);
            if window == *root || !hidden {
                found.push(window);
            }
        }
        true.into()
    }
    let mut context = (window, Vec::new());
    let _ = unsafe { EnumWindows(Some(visit), LPARAM((&raw mut context) as isize)) };
    context.1.reverse();
    context.1
}

fn bounds(window: HWND) -> Result<PixelRect> {
    let mut frame = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            size_of::<RECT>() as u32,
        )?;
    }
    Ok(PixelRect {
        x: frame.left,
        y: frame.top,
        width: (frame.right - frame.left).max(0) as u32,
        height: (frame.bottom - frame.top).max(0) as u32,
    })
}

fn read(
    device: &ID3D11Device,
    window: HWND,
    session: &CaptureSession,
    (deadline, scale): (Instant, f64),
) -> Result<Part> {
    session
        .ready
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| Error::new(ERROR_TIMEOUT.to_hresult(), "Window capture timed out"))?;
    let frame = session.pool.TryGetNextFrame()?;
    let place = bounds(window)?;
    unsafe {
        let source: ID3D11Texture2D = frame
            .Surface()?
            .cast::<IDirect3DDxgiInterfaceAccess>()?
            .GetInterface()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        source.GetDesc(&mut desc);
        let content = frame.ContentSize()?;
        let size = PixelSize {
            width: (content.Width.max(0) as u32).min(desc.Width),
            height: (content.Height.max(0) as u32).min(desc.Height),
        };
        if size.width == 0 || size.height == 0 {
            return Err(Error::new(E_FAIL, "The window has no picture"));
        }
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.ok_or(E_UNEXPECTED)?;
        let context = device.GetImmediateContext()?;
        context.CopyResource(&staging, &source);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let stride = size.width as usize * 4;
        let mut pixels = Vec::with_capacity(stride * size.height as usize);
        for y in 0..size.height as usize {
            let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
            pixels.extend_from_slice(std::slice::from_raw_parts(row, stride));
        }
        context.Unmap(&staging, 0);
        let framed = GetWindowLongW(window, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0
            || GetWindowLongW(window, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        let shadow = framed && !IsZoomed(window).as_bool();
        if shadow {
            clear_corners(&mut pixels, size, (CORNER * scale) as usize);
        }
        Ok(Part {
            bounds: PixelRect {
                width: size.width,
                height: size.height,
                ..place
            },
            shadow,
            pixels,
        })
    }
}

/// Outside the round corners the system has a piece of its own shadow in the picture.
fn clear_corners(pixels: &mut [u8], size: PixelSize, side: usize) {
    let (width, height) = (size.width as usize, size.height as usize);
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (index % width, index / width);
        let corner = x.min(width - 1 - x) < side && y.min(height - 1 - y) < side;
        if corner && pixel[3] < 128 && pixel[..3] == [0; 3] {
            *pixel = [0; 4];
        }
    }
}

/// Back to front.
fn compose(parts: &[Part], scale: f64) -> Image {
    let (reach, fall) = ((REACH * scale) as i32, (FALL * scale) as i32);
    let sides = parts.iter().map(|part| {
        let PixelRect {
            x,
            y,
            width,
            height,
        } = part.bounds;
        let (right, bottom) = (x + width as i32, y + height as i32);
        if part.shadow {
            [
                x - reach,
                y - reach + fall,
                right + reach,
                bottom + reach + fall,
            ]
        } else {
            [x, y, right, bottom]
        }
    });
    let [left, top, right, bottom] = sides
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
        .unwrap_or_default();
    let (width, height) = ((right - left) as usize, (bottom - top) as usize);
    let mut pixels = vec![0; width * height * 4];
    for part in parts {
        let (x, y) = (
            (part.bounds.x - left) as usize,
            (part.bounds.y - top) as usize,
        );
        let wide = part.bounds.width as usize;
        if part.shadow {
            let mut mask = vec![0u8; width * height];
            for (row, line) in part.pixels.chunks_exact(wide * 4).enumerate() {
                let row = y + row + fall as usize;
                if row >= height {
                    break;
                }
                let to = &mut mask[row * width + x..][..wide];
                for (to, pixel) in to.iter_mut().zip(line.as_chunks::<4>().0) {
                    *to = pixel[3];
                }
            }
            blur(&mut mask, width, (reach / 3) as usize);
            for (pixel, shade) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(mask) {
                over(pixel, [0, 0, 0, (u32::from(shade) * STRENGTH / 255) as u8]);
            }
        }
        for (row, line) in part.pixels.chunks_exact(wide * 4).enumerate() {
            let to = &mut pixels[((y + row) * width + x) * 4..][..wide * 4];
            for (to, pixel) in to
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(line.as_chunks::<4>().0)
            {
                over(to, *pixel);
            }
        }
    }
    let size = PixelSize {
        width: width as u32,
        height: height as u32,
    };
    Image::new(size, pixels)
}

/// Premultiplied.
fn over(under: &mut [u8; 4], pixel: [u8; 4]) {
    let rest = 255 - u32::from(pixel[3]);
    for (under, new) in under.iter_mut().zip(pixel) {
        *under = (u32::from(new) + (u32::from(*under) * rest + 127) / 255).min(255) as u8;
    }
}

/// Three boxes of `radius` in both directions: close to a Gaussian, ends after `3 * radius`.
fn blur(mask: &mut [u8], width: usize, radius: usize) {
    let height = mask.len() / width;
    let mut line = Vec::new();
    let mut pass = |mask: &mut [u8], start: usize, step: usize, count: usize| {
        for _ in 0..3 {
            line.clear();
            line.extend((0..count).map(|at| mask[start + at * step]));
            let get = |at: usize| u32::from(line.get(at).copied().unwrap_or(0));
            let mut sum: u32 = (0..radius).map(get).sum();
            for at in 0..count {
                sum += get(at + radius);
                mask[start + at * step] = (sum / (2 * radius as u32 + 1)) as u8;
                if at >= radius {
                    sum -= get(at - radius);
                }
            }
        }
    };
    for y in 0..height {
        pass(mask, y * width, 1, width);
    }
    for x in 0..width {
        pass(mask, x, width, height);
    }
}
