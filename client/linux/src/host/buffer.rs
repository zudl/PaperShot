use std::io;
use std::os::fd::{FromRawFd as _, OwnedFd};
use std::ptr::null_mut;

use cairo::ImageSurface;
use papershot_core::geometry::{PixelRect, PixelSize};
use x11rb::connection::Connection as _;
use x11rb::protocol::shm::{ConnectionExt as _, Seg};
use x11rb::protocol::xproto::{Gcontext, ImageFormat};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::WindowId;
use super::desk::other;
use crate::canvas::surface_of;

/// The pixels of a window, in memory shared with the X server.
pub struct Buffer {
    pub size: PixelSize,
    pub surface: ImageSurface,
    segment: Seg,
    start: *mut libc::c_void,
    length: usize,
}

impl Buffer {
    pub fn new(conn: &RustConnection, size: PixelSize) -> io::Result<Self> {
        let length = size.width as usize * size.height as usize * 4;
        let (fd, start) = unsafe {
            let fd = libc::memfd_create(c"window".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = OwnedFd::from_raw_fd(fd);
            let own = std::os::fd::AsRawFd::as_raw_fd(&fd);
            if libc::ftruncate(own, length as libc::off_t) != 0 {
                return Err(io::Error::last_os_error());
            }
            let access = libc::PROT_READ | libc::PROT_WRITE;
            let start = libc::mmap(null_mut(), length, access, libc::MAP_SHARED, own, 0);
            if start == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            (fd, start)
        };
        let made = unsafe { surface_of(start.cast(), size) }.and_then(|surface| {
            let segment = conn.generate_id().map_err(other)?;
            let attached = conn.shm_attach_fd(segment, fd, true).map_err(other)?;
            attached.check().map_err(other)?;
            Ok((surface, segment))
        });
        match made {
            Ok((surface, segment)) => Ok(Self {
                size,
                surface,
                segment,
                start,
                length,
            }),
            Err(error) => {
                unsafe { libc::munmap(start, length) };
                Err(error)
            }
        }
    }

    /// The server has read the pixels when it returns.
    pub fn show(
        &self,
        conn: &RustConnection,
        window: WindowId,
        gc: Gcontext,
        depth: u8,
        part: PixelRect,
    ) -> io::Result<()> {
        self.surface.flush();
        let (x, y) = (part.x as i16, part.y as i16);
        conn.shm_put_image(
            window,
            gc,
            self.size.width as u16,
            self.size.height as u16,
            x as u16,
            y as u16,
            part.width as u16,
            part.height as u16,
            x,
            y,
            depth,
            ImageFormat::Z_PIXMAP.into(),
            false,
            self.segment,
            0,
        )
        .map_err(other)?;
        conn.sync().map_err(other)
    }

    pub fn free(self, conn: &RustConnection) {
        let _ = conn.shm_detach(self.segment);
        self.surface.finish();
        unsafe { libc::munmap(self.start, self.length) };
    }
}
