//! x86: port I/O instructions, and PCI configuration mechanism #1.

use super::{PciError, PciLocation, Unavailable, Width};
use crate::util::sync::IrqSpinLock;
use crate::arch::port;

pub const PORT_IO: bool = true;

/// Reads `width` from `port`.
///
/// # Safety
/// `port` must be a port the machine really has, and reading it must be
/// harmless to the rest of the kernel.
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

/// Writes `width` to `port`.
///
/// # Safety
/// As [`port_read`], for writing.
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

const PCI_CONFIG_ADDRESS: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

/// The address/data port pair is a two-step transaction.
static PCI_LOCK: IrqSpinLock<()> = IrqSpinLock::new(());

/// The dword-aligned config address for `location`/`reg`.
fn pci_address(location: &PciLocation, reg: u32) -> Result<u32, PciError> {
    if location.segment != 0 || reg > 0xFF {
        // Other segments and extended config space need ECAM.
        return Err(PciError::Unsupported);
    }
    if location.bus > 0xFF || location.device > 0x1F || location.function > 0x7 {
        return Err(PciError::BadAddress);
    }
    Ok(0x8000_0000
        | (u32::from(location.bus) << 16)
        | (u32::from(location.device) << 11)
        | (u32::from(location.function) << 8)
        | (reg & 0xFC))
}

/// Reads the config dword containing `reg`.
pub fn pci_read_dword(location: &PciLocation, reg: u32) -> Result<u32, PciError> {
    let address = pci_address(location, reg)?;
    let _guard = PCI_LOCK.lock();
    // SAFETY: the standard PCI configuration mechanism #1 ports.
    Ok(unsafe {
        port::outl(PCI_CONFIG_ADDRESS, address);
        port::inl(PCI_CONFIG_DATA)
    })
}

/// Writes the config dword containing `reg`.
pub fn pci_write_dword(location: &PciLocation, reg: u32, value: u32) -> Result<(), PciError> {
    let address = pci_address(location, reg)?;
    let _guard = PCI_LOCK.lock();
    // SAFETY: see `pci_read_dword`.
    unsafe {
        port::outl(PCI_CONFIG_ADDRESS, address);
        port::outl(PCI_CONFIG_DATA, value);
    }
    Ok(())
}
