//! Loading and enabling the firmware's hardware description.

use core::fmt;

use dx_acpi::{Acpi, AcpiError};
use dx_acpi as acpi;
use dx_base::firmware::boot_info::HardwareDescription;

/// A failure in the firmware's hardware description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareError {
    Acpi(AcpiError),
}

impl From<AcpiError> for HardwareError {
    fn from(err: AcpiError) -> Self {
        HardwareError::Acpi(err)
    }
}

impl fmt::Display for HardwareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HardwareError::Acpi(err) => write!(f, "ACPI: {err}"),
        }
    }
}

impl core::error::Error for HardwareError {}

/// Loads the hardware description: starts ACPICA and its namespace, or nothing for a device tree.
pub fn load(hardware: &HardwareDescription<'_>) -> Result<(), HardwareError> {
    match hardware {
        HardwareDescription::Fdt(_) => Ok(()),
        HardwareDescription::Acpi(root) => Ok(acpi::init(root)?),
    }
}

/// Enables the hardware description: ACPI mode, events and device initialization methods.
pub fn enable(hardware: &HardwareDescription<'_>) -> Result<(), HardwareError> {
    match hardware {
        HardwareDescription::Fdt(_) => Ok(()),
        HardwareDescription::Acpi(_) => Ok(acpi::enable()?),
    }
}

/// Shows which description is in use, with the ACPICA level once it has started.
pub fn describe<'a>(hardware: &'a HardwareDescription<'a>) -> impl fmt::Display + 'a {
    struct Description<'a>(&'a HardwareDescription<'a>);

    impl fmt::Display for Description<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self.0 {
                HardwareDescription::Fdt(_) => write!(f, "FDT"),
                HardwareDescription::Acpi(_) => match Acpi::get() {
                    Some(acpi) => write!(f, "ACPI ({})", acpi.level()),
                    None => write!(f, "ACPI"),
                },
            }
        }
    }

    Description(hardware)
}
