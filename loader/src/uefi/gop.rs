//! Graphics Output Protocol

use core::ffi::c_void;
use core::ptr;
use bootproto::{Framebuffer, PixelFormat};
use crate::uefi::{impl_error, types};
use crate::uefi::types::{EfiBootServices, EFI_GRAPHICS_OUTPUT_PROTOCOL_GUID, efi_is_error, EFI_NOT_FOUND, EfiGraphicsOutputProtocol};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GopError {
    NotFound,
    LocateFailed,
    NullMode,
    NoLinearFramebuffer,
    UnsupportedPixelFormat,
    InconsistentGeometry,
}

impl_error!(GopError {
    Self::NotFound => "no graphics output protocol",
    Self::LocateFailed => "locating the graphics output protocol failed",
    Self::NullMode => "the graphics output protocol has no mode information",
    Self::NoLinearFramebuffer => "no linear framebuffer",
    Self::UnsupportedPixelFormat => "unsupported pixel format",
    Self::InconsistentGeometry => "framebuffer geometry does not fit its size",
});

impl GopError {
    pub const fn describe(self) -> &'static str {
        match self {
            GopError::NotFound => "GOP not found",
            GopError::LocateFailed => "GOP LocateProtocol failed",
            GopError::NullMode => "GOP reported a null mode",
            GopError::NoLinearFramebuffer => "GOP has no linear framebuffer",
            GopError::UnsupportedPixelFormat => "GOP pixel format unsupported",
            GopError::InconsistentGeometry => "GOP geometry does not fit its framebuffer",
        }
    }
}

/// Locates the GOP
///
/// # Safety
/// `boot_services` must be valid
pub unsafe fn locate_gop(boot_services: *mut EfiBootServices) -> Result<Framebuffer, GopError> {
    let mut interface: *mut c_void = ptr::null_mut();

    // SAFETY: upheld by the caller.
    let status = unsafe {
        ((*boot_services).locate_protocol)(&EFI_GRAPHICS_OUTPUT_PROTOCOL_GUID, ptr::null_mut(), &mut interface)
    };

    if efi_is_error(status) {
        return Err(if status == EFI_NOT_FOUND { GopError::NotFound } else { GopError::LocateFailed });
    }
    if interface.is_null() {
        return Err(GopError::NotFound);
    }

    let gop = interface as *mut EfiGraphicsOutputProtocol;

    // SAFETY: a successful `LocateProtocol` returns valid protocol interface.
    let mode = unsafe { (*gop).mode };
    if mode.is_null() {
        return Err(GopError::NullMode);
    }
    // SAFETY: checked non-null above.
    let mode = unsafe { &*mode };
    if mode.info.is_null() {
        return Err(GopError::NullMode);
    }
    // SAFETY: checked non-null above.
    let info = unsafe { &*mode.info };

    let format = match info.pixel_format {
        types::PIXEL_RGB_RESERVED_8BIT_PER_COLOR => PixelFormat::Rgbx8,
        types::PIXEL_BGR_RESERVED_8BIT_PER_COLOR => PixelFormat::Bgrx8,
        types::PIXEL_BIT_MASK => {
            let masks = info.pixel_information;
            match (masks.red_mask, masks.green_mask, masks.blue_mask) {
                (0x0000_00FF, 0x0000_FF00, 0x00FF_0000) => PixelFormat::Rgbx8,
                (0x00FF_0000, 0x0000_FF00, 0x0000_00FF) => PixelFormat::Bgrx8,
                _ => return Err(GopError::UnsupportedPixelFormat),
            }
        }
        _ => return Err(GopError::NoLinearFramebuffer),
    };

    let base = usize::try_from(mode.frame_buffer_base).map_err(|_| GopError::NoLinearFramebuffer)?;
    if base == 0 || mode.frame_buffer_size == 0 {
        return Err(GopError::NoLinearFramebuffer);
    }

    let (width, height, stride) = (info.horizontal_resolution, info.vertical_resolution, info.pixels_per_scan_line);
    if width == 0 || height == 0 || stride < width {
        return Err(GopError::InconsistentGeometry);
    }
    // The last pixel of the last row must lie inside buffer.
    let last_pixel = (height as u64 - 1) * stride as u64 + width as u64;
    if last_pixel * 4 > mode.frame_buffer_size as u64 {
        return Err(GopError::InconsistentGeometry);
    }

    Ok(Framebuffer {
        base: base as u64,
        size: mode.frame_buffer_size as u64,
        width,
        height,
        stride,
        format,
    })
}