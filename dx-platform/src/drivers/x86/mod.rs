//! Drivers for x86_64 hardware.

pub mod acpi_power;
pub mod apic;
#[cfg(feature = "driver-cmos-rtc")]
pub mod cmos_rtc;
pub mod lapic_timer;
