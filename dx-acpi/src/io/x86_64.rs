//! x86 port I/O.

use super::{Unavailable, Width};
use dx_arch::arch::port;

pub const PORT_IO: bool = true;

/// Reads `width` bits from `port`.
///
/// # Safety
/// `port` must exist, and reading it must be safe.
pub unsafe fn port_read(port: u16, width: Width) -> Result<u32, Unavailable> {
    // SAFETY: upheld by the caller.
    Ok(unsafe {
        match width {
            Width::W8 => u32::from(port::inb(port)),
            Width::W16 => u32::from(port::inw(port)),
            Width::W32 => port::inl(port),
        }
    })
}

/// Writes `width` bits to `port`.
///
/// # Safety
/// `port` must exist, and writing to it must be safe.
pub unsafe fn port_write(port: u16, width: Width, value: u32) -> Result<(), Unavailable> {
    // SAFETY: upheld by the caller.
    unsafe {
        match width {
            Width::W8 => port::outb(port, value as u8),
            Width::W16 => port::outw(port, value as u16),
            Width::W32 => port::outl(port, value),
        }
    }
    Ok(())
}
