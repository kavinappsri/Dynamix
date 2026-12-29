//! ACPI devices and tables. `_CRS` resources are loaded only when a driver asks for them.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{Device, IoPorts, IrqSpec, Origin, Resource, register};
use dx_base::util::irq::Irq;
use dx_acpi::{
    Acpi, AcpiError, AddressSpace, Device as AcpiDevice, MadtEntry, Resource as AcpiResource,
};
use dx_base::mem::addr::{PhysAddr, PhysRange};
use super::HardwareError;

pub(super) fn enumerate() -> Result<(), HardwareError> {
    let acpi = Acpi::get().ok_or(AcpiError::NotReady)?;
    let namespace = acpi.namespace()?;

    for device in namespace.all_devices()? {
        let Ok(info) = device.info() else { continue };

        let mut ids: Vec<String> = Vec::new();
        ids.extend(info.hardware_id);
        ids.extend(info.compatible_ids);
        let Some(first) = ids.first() else { continue };

        let name = match &info.unique_id {
            Some(unique) => format!("{first}:{unique}"),
            None => first.clone(),
        };
        register(Device::new(name, ids, Origin::Acpi(device), None));
    }

    // The MADT is optional; the FADT is required.
    if let Ok(madt) = acpi.madt() {
        // The local APIC base comes from its relocatable MSR.
        let windows = madt
            .entries()
            .filter_map(|entry| match entry {
                MadtEntry::IoApic { address, .. } => {
                    Some(Resource::Mem(PhysRange::new(PhysAddr::new(address as usize), IOAPIC_WINDOW)))
                }
                _ => None,
            })
            .collect();
        register_table("APIC", windows);
    }
    register_table("FACP", Vec::new());
    if acpi.ecam_regions().is_ok() {
        register_table("MCFG", Vec::new());
    }
    Ok(())
}

/// Size of an I/O APIC's register window.
const IOAPIC_WINDOW: usize = 0x1000;

fn register_table(signature: &str, resources: Vec<Resource>) {
    register(Device::new(
        String::from(signature),
        alloc::vec![String::from(signature)],
        Origin::AcpiTable,
        Some(resources),
    ));
}

/// Evaluates the device's `_CRS` into resources.
pub(super) fn load_resources(device: &AcpiDevice) -> Result<Vec<Resource>, AcpiError> {
    let described = match device.resources() {
        Ok(list) => list,
        // No `_CRS` means no resources.
        Err(AcpiError::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };

    let mut resources = Vec::new();
    for resource in described {
        match resource {
            AcpiResource::Io { min, length, .. } if length > 0 => {
                resources.push(Resource::Io(IoPorts::new(min, u16::from(length))));
            }
            AcpiResource::FixedIo { base, length } if length > 0 => {
                resources.push(Resource::Io(IoPorts::new(base, u16::from(length))));
            }
            AcpiResource::Memory { min, length, .. } if length > 0 => {
                resources.push(Resource::Mem(memory(min, length)));
            }
            // Address windows for children are not this device's registers.
            AcpiResource::Address { space: AddressSpace::Memory, produces: false, min, length, .. } if length > 0 => {
                resources.push(Resource::Mem(memory(min, length)));
            }
            AcpiResource::Address { space: AddressSpace::Io, produces: false, min, length, .. } if length > 0 => {
                if let (Ok(base), Ok(count)) = (u16::try_from(min), u16::try_from(length)) {
                    resources.push(Resource::Io(IoPorts::new(base, count)));
                }
            }
            AcpiResource::Irq { lines, trigger, polarity, .. } => {
                for line in lines {
                    resources.push(Resource::Irq(IrqSpec { irq: Irq(line), trigger, polarity }));
                }
            }
            _ => {}
        }
    }
    Ok(resources)
}

fn memory(base: u64, length: u64) -> PhysRange {
    PhysRange::new(PhysAddr::new(base as usize), length as usize)
}
