//! Architecture-specific I/O ports and legacy PCI configuration access.
//!
//! On architectures without port I/O, operations return [`Unavailable`].

#[cfg_attr(target_arch = "x86_64", path = "x86_64.rs")]
#[cfg_attr(not(target_arch = "x86_64"), path = "unavailable.rs")]
mod imp;

pub use imp::{PORT_IO, pci_read_dword, pci_write_dword, port_read, port_write};

use dx_base::util::error::impl_error;
/// Port I/O is unavailable on this architecture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unavailable;

/// Width of a port access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    W8,
    W16,
    W32,
}

impl Width {
    /// From ACPICA's width in bits.
    pub const fn from_bits(bits: u32) -> Option<Self> {
        match bits {
            8 => Some(Self::W8),
            16 => Some(Self::W16),
            32 => Some(Self::W32),
            _ => None,
        }
    }
}

/// A PCI function, as ACPICA names it (`ACPI_PCI_ID`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciLocation {
    pub segment: u16,
    pub bus: u16,
    pub device: u16,
    pub function: u16,
}

/// Why a PCI configuration access failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PciError {
    /// No port I/O, or access requires unsupported ECAM.
    Unsupported,
    /// Location or register is out of range.
    #[allow(dead_code)]
    BadAddress,
}

impl_error!(PciError {
    Self::Unsupported => "PCI configuration access is not supported here",
    Self::BadAddress => "PCI location or register out of range",
});
