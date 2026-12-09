//! ACPI power-off (sleep state S5) for x86_64, through ACPICA.

use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::system_power::{self, SystemPower};
use crate::firmware::acpi::{Acpi, AcpiError, SleepState};
use crate::device::Device;
use crate::runtime::power::PowerError;

struct AcpiPower;

impl SystemPower for AcpiPower {
    fn power_off(&self) -> Result<(), PowerError> {
        let acpi = Acpi::get().ok_or(PowerError::Unsupported)?;
        // Success never returns, so anything that comes back is a failure.
        acpi.enter_sleep(SleepState::S5).map_err(|_| PowerError::Failed)
    }
}

/// Registers power-off when the FADT and namespace provide `_S5`.
/// Runs after `hardware.init()` loads the namespace.
fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let acpi = Acpi::get().ok_or(ProbeError::Firmware)?;
    match acpi.sleep_type_data(SleepState::S5) {
        Ok(_) => {}
        // Firmware does not describe soft-off.
        Err(AcpiError::NotReady | AcpiError::NotFound) => return Err(ProbeError::NotPresent),
        Err(_) => return Err(ProbeError::Firmware),
    }

    system_power::register(dev, AcpiPower);
    Ok(())
}

driver! {
    name: "acpi-power",
    matches: [Match::AcpiTable("FACP")],
    probe: probe,
}
