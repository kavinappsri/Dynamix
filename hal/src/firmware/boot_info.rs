//! The boot information handed to the kernel at start.
//!
//! It keeps the kernel independent of how the machine booted (device tree,
//! UEFI + ACPI, ...) and so of the architecture.

use crate::firmware::acpi::{AcpiRoot, AcpiError};
use crate::mem::addr::PhysRange;
use crate::firmware::dtb::Dtb;
use crate::firmware::framebuffer::FirmwareFramebuffer;

/// Most usable-RAM regions a [`RegionList`] can hold.
pub const MAX_MEMORY_REGIONS: usize = 32;

#[derive(Clone, Copy)]
pub struct RegionList {
    regions: [PhysRange; MAX_MEMORY_REGIONS],
    count: usize,
}

impl RegionList {
    pub const fn empty() -> Self {
        Self {
            regions: [PhysRange::EMPTY; MAX_MEMORY_REGIONS],
            count: 0,
        }
    }

    pub fn from_fill(f: impl FnOnce(&mut [PhysRange]) -> usize) -> Self {
        let mut regions = [PhysRange::EMPTY; MAX_MEMORY_REGIONS];
        let written = f(&mut regions);
        let count = written.min(MAX_MEMORY_REGIONS);
        Self { regions, count }
    }

    pub fn as_slice(&self) -> &[PhysRange] {
        &self.regions[..self.count]
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// Why bringing up the hardware description failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareError {
    /// ACPI would not start.
    Acpi(AcpiError),
}

impl From<AcpiError> for HardwareError {
    fn from(err: AcpiError) -> Self {
        HardwareError::Acpi(err)
    }
}

impl core::fmt::Display for HardwareError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            HardwareError::Acpi(err) => write!(f, "ACPI: {err}"),
        }
    }
}

impl core::error::Error for HardwareError {}

/// The firmware-provided hardware description, whichever form the platform
/// handed the kernel.
pub enum HardwareDescription<'a> {
    /// A Flattened Device Tree blob
    Fdt(Dtb<'a>),
    /// ACPI: the RSDP, with ACPICA doing the reading (see [`AcpiRoot`]).
    Acpi(AcpiRoot),
}

impl HardwareDescription<'_> {
    pub fn init(&self) -> Result<(), HardwareError> {
        match self {
            HardwareDescription::Fdt(_) => Ok(()),
            HardwareDescription::Acpi(acpi) => Ok(acpi.init()?),
        }
    }

    pub fn enable(&self) -> Result<(), HardwareError> {
        match self {
            HardwareDescription::Fdt(_) => Ok(()),
            HardwareDescription::Acpi(acpi) => Ok(acpi.enable()?),
        }
    }
}


impl core::fmt::Display for HardwareDescription<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            HardwareDescription::Fdt(_) => write!(f, "FDT"),
            HardwareDescription::Acpi(acpi) => write!(f, "{acpi}"),
        }
    }
}

/// Basic services and hardware description handed to the kernel's entry point
/// (see [`entry!`](crate::entry)), regardless of arch or bootloader.
pub struct BootInfo<'a> {
    /// The firmware/bootloader's hardware description
    pub hardware: Option<HardwareDescription<'a>>,

    /// Usable RAM regions discovered during boot.
    pub memory_regions: RegionList,

    /// The physical range `hardware` itself occupies, if it needs protecting
    /// from the PMM handing it out as free RAM.
    pub hardware_reserved_range: Option<PhysRange>,

    /// A framebuffer set up by firmware before the kernel took over, if any.
    pub framebuffer: Option<FirmwareFramebuffer>,
}

impl<'a> BootInfo<'a> {
    /// Builds an empty `BootInfo` with every field absent.
    pub const fn empty() -> Self {
        Self {
            hardware: None,
            memory_regions: RegionList::empty(),
            hardware_reserved_range: None,
            framebuffer: None,
        }
    }
}
