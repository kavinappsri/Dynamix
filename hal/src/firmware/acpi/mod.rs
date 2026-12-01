//! ACPI for the kernel, powered by Intel ACPICA.

mod error;
mod io;
mod madt;
mod namespace;
mod raw;
mod resource;
mod sleep;
mod spcr;
mod subsystem;
mod table;

pub mod ec;
pub mod events;
pub mod object;
pub mod osl;

pub use error::AcpiError;
pub use madt::{Madt, MadtEntries, MadtEntry};
pub use namespace::{Device, DeviceInfo, Namespace};
pub use resource::{AddressSpace, Resource};
pub use sleep::SleepState;
pub use spcr::SerialAddress;
pub use subsystem::{Acpi, AcpiLevel};

use core::fmt;

use crate::mem::addr::PhysAddr;

/// The ACPI description of a machine, as the bootloader found it: where the
/// RSDP is, and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiRoot {
    rsdp: PhysAddr,
}

impl AcpiRoot {
    /// Wraps the physical address of the RSDP.
    pub const fn new(rsdp: PhysAddr) -> Self {
        Self { rsdp }
    }

    /// Physical address of the RSDP.
    pub const fn rsdp(&self) -> PhysAddr {
        self.rsdp
    }

    /// Starts ACPICA: loads the static tables and the AML namespace.
    pub fn init(&self) -> Result<(), AcpiError> {
        Acpi::start(self.rsdp)
    }

    /// Switches the hardware into ACPI mode: events, the SCI handler, and the
    /// device/region initialization methods (`_REG`, `_STA`, `_INI`).
    pub fn enable(&self) -> Result<(), AcpiError> {
        self.acpi().ok_or(AcpiError::NotReady)?.enable()
    }

    /// ACPICA itself, if [`init`](Self::init) worked.
    pub fn acpi(&self) -> Option<&'static Acpi> {
        Acpi::get()
    }
}

impl fmt::Display for AcpiRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.acpi() {
            Some(acpi) => write!(f, "ACPI ({})", acpi.level()),
            None => write!(f, "ACPI"),
        }
    }
}
