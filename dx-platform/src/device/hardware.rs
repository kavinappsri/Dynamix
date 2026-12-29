//! Loading and enabling the firmware's hardware description.

use core::fmt;

use dx_acpi::{Acpi, AcpiError};
use dx_acpi as acpi;
use dx_base::firmware::boot_info::HardwareDescription;
use dx_base::mem::addr::PhysAddr;
use dx_kcore::runtime::klog::{self, Level, Source};
use dx_kcore::runtime::pci;

static LOG: Source = Source::new("hardware");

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
        HardwareDescription::Acpi(root) => {
            acpi::init(root)?;
            // Before AML runs: it may reach PCI configuration space.
            describe_ecam();
            Ok(())
        }
    }
}

/// Registers the ECAM windows the MCFG lists. Without one, x86 uses ports.
fn describe_ecam() {
    let Some(regions) = Acpi::get().and_then(|acpi| acpi.ecam_regions().ok()) else { return };
    for region in regions {
        // The table's base is that of bus 0.
        let first = region.base + (u64::from(region.first_bus) << 20);
        let added = usize::try_from(first).map_err(|_| pci::Error::BadAddress).and_then(|first| {
            pci::add_ecam(region.segment, region.first_bus, region.last_bus, PhysAddr::new(first))
        });
        if let Err(error) = added {
            klog::log(&LOG, Level::Warn, format_args!("MCFG segment {}: {error}", region.segment));
        }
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
