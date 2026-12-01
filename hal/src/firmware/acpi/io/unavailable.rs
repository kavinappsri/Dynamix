//! Architectures without port I/O (Arm). Everything fails with
//! [`Unavailable`] / [`PciError::Unsupported`].
//!
//! TODO(acpi-arm): PCI configuration on these machines is ECAM, described by
//! the MCFG table; add it here once ACPI is used on Arm.

use super::{PciError, PciLocation, Unavailable, Width};

pub const PORT_IO: bool = false;

/// # Safety
/// Same contract as the x86 version; this one never touches hardware.
pub unsafe fn port_read(_port: u16, _width: Width) -> Result<u32, Unavailable> {
    Err(Unavailable)
}

/// # Safety
/// Same contract as the x86 version; this one never touches hardware.
pub unsafe fn port_write(_port: u16, _width: Width, _value: u32) -> Result<(), Unavailable> {
    Err(Unavailable)
}

pub fn pci_read_dword(_location: &PciLocation, _reg: u32) -> Result<u32, PciError> {
    Err(PciError::Unsupported)
}

pub fn pci_write_dword(_location: &PciLocation, _reg: u32, _value: u32) -> Result<(), PciError> {
    Err(PciError::Unsupported)
}
