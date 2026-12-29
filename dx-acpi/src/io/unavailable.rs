//! Port I/O stubs for architectures that do not support it.

use super::{Unavailable, Width};

pub const PORT_IO: bool = false;

/// # Safety
/// Same contract as the x86 version; always returns [`Unavailable`].
pub unsafe fn port_read(_port: u16, _width: Width) -> Result<u32, Unavailable> {
    Err(Unavailable)
}

/// # Safety
/// Same contract as the x86 version; always returns [`Unavailable`].
pub unsafe fn port_write(_port: u16, _width: Width, _value: u32) -> Result<(), Unavailable> {
    Err(Unavailable)
}
