use papershot_core::canvas::Segment;
use papershot_core::ear::{Command, Ear, OUT, SIZE, rim};
use papershot_core::event::View;
use papershot_core::geometry::{PixelRect, Point, Size};
use papershot_core::slip;
use papershot_core::surface::Surface;
use papershot_core::title::Title;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreatePolygonRgn, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, SetWindowRgn,
    WINDING,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
};
use windows::core::{Error, Result};

use crate::host::{self, Host, Kind};

/// Below the title row of `owner`, which keeps it at its side.
pub(crate) fn attach<S: Surface + 'static>(
    owner: &Host<S>,
    command: impl Fn(Command) + 'static,
) -> Result<Option<Host<Ear>>> {
    let Some(window) = owner.window() else {
        return Ok(None);
    };
    let (bounds, left) = place(window)?;
    let mut ear = Ear::fixed();
    ear.turn(left);
    let ear = Host::open(
        Kind::Tab(window),
        bounds,
        ear,
        move |_, asked| command(asked),
        || {},
    )?;
    let Some(own) = ear.window() else {
        return Ok(None);
    };
    shape(own, left);
    let tab = ear.clone();
    owner.keep_beside(own, move || {
        let Ok((bounds, left)) = place(window) else {
            return;
        };
        let (width, height) = (bounds.width as i32, bounds.height as i32);
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        let _ = unsafe { SetWindowPos(own, None, bounds.x, bounds.y, width, height, flags) };
        shape(own, left);
        tab.update(|ear| ear.turn(left));
    });
    Ok(Some(ear))
}

/// On the left when the display ends on the right, over the window when it ends there too; `true`:
/// left.
fn place(window: HWND) -> Result<(PixelRect, bool)> {
    let mut frame = RECT::default();
    let mut inside = POINT::default();
    let (scale, room) = unsafe {
        // Without the invisible border for resizing.
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            size_of::<RECT>() as u32,
        )?;
        if !ClientToScreen(window, &mut inside).as_bool() {
            return Err(Error::from_thread());
        }
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        (
            f64::from(GetDpiForWindow(window)) / 96.0,
            host::work_area(monitor)?,
        )
    };
    let px = |logical: f64| (logical * scale).round() as i32;
    let (width, height) = (px(SIZE.width), px(SIZE.height));
    let start = room.x;
    let end = start + room.width as i32;
    let outside = frame.right + width > end;
    let left = outside && frame.left - width >= start;
    // Over the window it would hide the end of the strip with the link.
    let below = if outside && !left { slip::HEIGHT } else { 0.0 };
    let bounds = PixelRect {
        x: if left {
            frame.left - width
        } else {
            frame.right.min(end - width)
        },
        y: inside.y + px(Title::HEIGHT + below + 8.0),
        width: width as u32,
        height: height as u32,
    };
    Ok((bounds, left))
}

/// Cuts off what is outside the painted rim: the window itself is opaque.
fn shape(window: HWND, left: bool) {
    let mut area = RECT::default();
    if unsafe { GetClientRect(window, &mut area) }.is_err() {
        return;
    }
    let scale = f64::from(unsafe { GetDpiForWindow(window) }) / 96.0;
    let view = View {
        size: Size {
            width: area.right.into(),
            height: area.bottom.into(),
        },
        scale,
        dark: false,
    };
    let mut points = Vec::<Point>::new();
    for segment in rim(view, left, view.size.width - (OUT * scale).round()).0 {
        match segment {
            Segment::Cubic(a, b, end) => {
                const STEPS: i32 = 12;
                let from = points.last().copied().unwrap_or(end);
                points.extend((1..=STEPS).map(|step| {
                    let t = f64::from(step) / f64::from(STEPS);
                    let u = 1.0 - t;
                    let parts = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                    let at = |of: fn(Point) -> f64| {
                        let along = [from, a, b, end].map(of);
                        parts.iter().zip(along).map(|(part, at)| part * at).sum()
                    };
                    Point::new(at(|p| p.x), at(|p| p.y))
                }));
            }
            Segment::Move(at) | Segment::Line(at) => points.push(at),
            _ => {}
        }
    }
    let points: Vec<_> = points
        .iter()
        .map(|at| POINT {
            x: at.x.round() as i32,
            y: at.y.round() as i32,
        })
        .collect();
    unsafe {
        // The system owns the region afterwards.
        SetWindowRgn(window, Some(CreatePolygonRgn(&points, WINDING)), true);
    }
}
