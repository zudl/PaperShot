use std::io;

use papershot_core::canvas::Image;
use papershot_core::geometry::{PixelRect, PixelSize};
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::{ConnectionExt as _, Output as Id};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

use super::Frame;
use crate::host::Display;

/// A monitor as the X server knows it, by a connection of its own: on any thread.
#[derive(Clone, Debug)]
pub struct Output {
    pub display: Display,
    /// The compositors give their own names to those of XWayland.
    pub name: String,
    pub bounds: PixelRect,
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn outputs() -> io::Result<Vec<Output>> {
    let read = || {
        let (conn, screen) = x11rb::connect(None)?;
        read_outputs(&conn, conn.setup().roots[screen].root)
    };
    read().map_err(io::Error::other)
}

fn read_outputs(conn: &RustConnection, root: Window) -> Result<Vec<Output>> {
    let resources = conn.randr_get_screen_resources_current(root)?.reply()?;
    let mut outputs = Vec::new();
    for id in resources.outputs {
        let time = resources.config_timestamp;
        let output = conn.randr_get_output_info(id as Id, time)?.reply()?;
        if output.crtc == x11rb::NONE {
            continue;
        }
        let place = conn.randr_get_crtc_info(output.crtc, time)?.reply()?;
        outputs.push(Output {
            display: id,
            name: String::from_utf8_lossy(&output.name).into(),
            bounds: PixelRect {
                x: place.x.into(),
                y: place.y.into(),
                width: place.width.into(),
                height: place.height.into(),
            },
        });
    }
    Ok(outputs)
}

/// The screen of an X11 session.
pub fn frames(only: Option<Display>) -> io::Result<Vec<Frame>> {
    let take = || {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let scale = read_scale(&conn, root)?;
        let outputs = read_outputs(&conn, root)?;
        super::wanted(&outputs, only)?
            .into_iter()
            .map(|output| {
                Ok(Frame {
                    display: output.display,
                    image: read(&conn, root, output.bounds)?,
                    scale,
                })
            })
            .collect::<Result<_>>()
    };
    take().map_err(io::Error::other)
}

fn read(conn: &RustConnection, root: Window, area: PixelRect) -> Result<Image> {
    let PixelRect {
        x,
        y,
        width,
        height,
    } = area;
    let (x, y, wide, high) = (x as i16, y as i16, width as u16, height as u16);
    let mut pixels = conn
        .get_image(ImageFormat::Z_PIXMAP, root, x, y, wide, high, !0)?
        .reply()?
        .data;
    if pixels.len() != width as usize * height as usize * 4 {
        return Err("the screen has not 32 bits per pixel".into());
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    Ok(Image::new(PixelSize { width, height }, pixels))
}

/// Pixels of the X11 desktop per point, as the desktop tells its programs.
pub fn scale() -> io::Result<f64> {
    let read = || {
        let (conn, screen) = x11rb::connect(None)?;
        read_scale(&conn, conn.setup().roots[screen].root)
    };
    read().map_err(io::Error::other)
}

fn read_scale(conn: &RustConnection, root: Window) -> Result<f64> {
    let (name, kind) = (AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING);
    let settings = conn
        .get_property(false, root, name, kind, 0, 1 << 16)?
        .reply()?;
    let settings = String::from_utf8_lossy(&settings.value);
    let dpi = settings
        .lines()
        .find_map(|line| line.strip_prefix("Xft.dpi:")?.trim().parse::<f64>().ok());
    Ok(dpi.map_or(1.0, |dpi| (dpi / 96.0).max(1.0)))
}
