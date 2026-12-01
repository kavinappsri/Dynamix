//! The hardware access ACPI needs that only some architectures have: I/O
//! ports, and the legacy PCI configuration mechanism built on them.
//!
//! ACPICA, the embedded controller and the OS layer are all compiled on every
//! architecture. They go through this module for the parts that are x86
//! specific, so the one architecture split is here instead of scattered
//! through them. Where there is no port I/O the functions fail with
//! [`Unavailable`], which ACPICA reports as `AE_NOT_IMPLEMENTED`.

#[cfg_attr(target_arch = "x86_64", path = "x86_64.rs")]
#[cfg_attr(not(target_arch = "x86_64"), path = "unavailable.rs")]
mod imp;

pub use imp::{PORT_IO, pci_read_dword, pci_write_dword, port_read, port_write};

use crate::util::error::impl_error;
/// This architecture has no such access.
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
    /// Not possible here: no port I/O, or a segment or register that needs
    /// ECAM, which is not supported yet.
    Unsupported,
    /// The location or register is out of range. Only the x86 mechanism
    /// range-checks (the Arm one has no access at all yet).
    #[allow(dead_code)]
    BadAddress,
}

impl_error!(PciError {
    Self::Unsupported => "PCI configuration access is not supported here",
    Self::BadAddress => "PCI location or register out of range",
});
