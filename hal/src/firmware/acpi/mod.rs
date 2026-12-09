//! Kernel ACPI support, powered by ACPICA.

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

/// Physical address of the firmware-provided RSDP.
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

    /// Starts ACPICA and loads the tables and AML namespace.
    pub fn init(&self) -> Result<(), AcpiError> {
        Acpi::start(self.rsdp)
    }

    /// Enables ACPI mode, events, and device initialization methods.
    pub fn enable(&self) -> Result<(), AcpiError> {
        self.acpi().ok_or(AcpiError::NotReady)?.enable()
    }

    /// Returns ACPICA after successful initialization.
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
