//! Selects the firmware's console serial port, or the first bound port.

use crate::device::class::serial;
use dx_base::firmware::boot_info::HardwareDescription;

/// Selects the firmware-named serial port if it bound.
pub(super) fn select(hardware: &HardwareDescription<'static>) {
    let chosen = match hardware {
        HardwareDescription::Fdt(dtb) => dtb.stdout_node().and_then(|node| {
            serial::iter().find(|entry| entry.device.fdt().is_some_and(|candidate| candidate.offset() == node.offset()))
        }),
        HardwareDescription::Acpi(_) => acpi::choice(),
    };

    if let Some(entry) = chosen {
        serial::prefer(entry);
    }
}

mod acpi {
    use crate::device::class::serial::{self, Serial};
    use dx_acpi::{Acpi, SerialAddress};
    use crate::device::{Device, Resource};
    use crate::device::registry::Entry;

    /// Finds the serial port at the SPCR address.
    pub(super) fn choice() -> Option<&'static Entry<dyn Serial>> {
        let address = Acpi::get()?.console_serial().ok()?;
        serial::iter().find(|entry| uses_address(entry.device, address))
    }

    fn uses_address(device: &Device, address: SerialAddress) -> bool {
        let Ok(resources) = device.resources() else { return false };
        resources.iter().any(|resource| match (resource, address) {
            (Resource::Io(ports), SerialAddress::Io(base)) => ports.base() == base,
            (Resource::Mem(range), SerialAddress::Memory(base)) => range.start().as_usize() as u64 == base,
            _ => false,
        })
    }
}
