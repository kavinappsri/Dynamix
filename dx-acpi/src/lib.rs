//! Kernel ACPI support, powered by ACPICA.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

mod error;
mod io;
mod madt;
mod mcfg;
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
pub use mcfg::EcamRegion;
pub use namespace::{Device, DeviceInfo, Namespace};
pub use resource::{AddressSpace, Resource};
pub use sleep::SleepState;
pub use spcr::SerialAddress;
pub use subsystem::{Acpi, AcpiLevel};

use dx_kcore::runtime::klog::Source;

use dx_base::firmware::boot_info::AcpiRoot;

/// Log source for ACPICA's output and the ACPI subsystem.
pub(crate) static ACPI_LOG: Source = Source::new("acpi");

/// Starts ACPICA and loads the tables and AML namespace.
pub fn init(root: &AcpiRoot) -> Result<(), AcpiError> {
    Acpi::start(root.rsdp())
}

/// Enables ACPI mode, events, and device initialization methods.
pub fn enable() -> Result<(), AcpiError> {
    Acpi::get().ok_or(AcpiError::NotReady)?.enable()
}
