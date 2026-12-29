//! Architecture-independent information passed to the kernel at boot.

use crate::mem::addr::{PhysAddr, PhysRange};
use crate::firmware::dtb::Dtb;
use crate::framebuffer::FirmwareFramebuffer;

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


/// Physical address RSDP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiRoot {
    rsdp: PhysAddr,
}

impl AcpiRoot {
    /// Creates an ACPI root from the RSDP address.
    pub const fn new(rsdp: PhysAddr) -> Self {
        Self { rsdp }
    }

    /// Physical address of the RSDP.
    pub const fn rsdp(&self) -> PhysAddr {
        self.rsdp
    }
}

/// Firmware-provided hardware description.
pub enum HardwareDescription<'a> {
    /// Flattened Device Tree.
    Fdt(Dtb<'a>),
    /// ACPI root
    Acpi(AcpiRoot),
}


impl core::fmt::Display for HardwareDescription<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            HardwareDescription::Fdt(_) => write!(f, "FDT"),
            HardwareDescription::Acpi(_) => write!(f, "ACPI"),
        }
    }
}

/// Boot services and hardware description passed to the kernel entry point.
pub struct BootInfo<'a> {
    /// Firmware or bootloader hardware description.
    pub hardware: Option<HardwareDescription<'a>>,

    /// Usable RAM regions discovered during boot.
    pub memory_regions: RegionList,

    /// Physical range occupied by `hardware`, if it must be reserved.
    pub hardware_reserved_range: Option<PhysRange>,

    /// Firmware-provided framebuffer, if any.
    pub framebuffer: Option<FirmwareFramebuffer>,
}

impl<'a> BootInfo<'a> {
    /// Creates an empty `BootInfo`.
    pub const fn empty() -> Self {
        Self {
            hardware: None,
            memory_regions: RegionList::empty(),
            hardware_reserved_range: None,
            framebuffer: None,
        }
    }
}
