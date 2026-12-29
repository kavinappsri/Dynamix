//! PCI host bridges that are reached through ECAM.

use crate::driver;
use crate::device::{Device, Resource, pci as bus};
use crate::device::driver::{Match, ProbeError};
use dx_kcore::runtime::pci;

const BUS_SIZE: usize = 1 << 20;

/// A device-tree host bridge. `reg` is the ECAM window, starting at the first
/// bus of `bus-range`.
fn probe_fdt(dev: &'static Device) -> Result<(), ProbeError> {
    let node = dev.fdt().ok_or(ProbeError::Firmware)?;
    // Not `Device::mem`: that would map every bus at once.
    let window = dev
        .resources()?
        .iter()
        .find_map(|resource| match resource {
            Resource::Mem(range) => Some(*range),
            _ => None,
        })
        .ok_or(ProbeError::MissingResource)?;

    let bus_range = node.property("bus-range").map(|property| property.value());
    let cell = |index: usize| {
        let bytes = bus_range?.get(index * 4..index * 4 + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    };
    let first = u8::try_from(cell(0).unwrap_or(0)).map_err(|_| ProbeError::Firmware)?;
    let buses = window.len() / BUS_SIZE;
    if buses == 0 {
        return Err(ProbeError::Firmware);
    }
    // No more buses than the window covers.
    let covered = usize::from(first) + buses - 1;
    let last = (cell(1).unwrap_or(0xFF) as usize).min(covered).min(0xFF) as u8;
    let segment = node.property("linux,pci-domain").and_then(|property| property.as_u32()).unwrap_or(0);
    let segment = u16::try_from(segment).map_err(|_| ProbeError::Firmware)?;

    pci::add_ecam(segment, first, last, window.start()).map_err(|_| ProbeError::InitFailed)?;
    let windows = bus::host_windows(dev);
    bus::enumerate(dev, segment, first, last, Some(windows)).map_err(|_| ProbeError::InitFailed)
}

/// The host bridges of an ACPI machine; their windows were registered when the
/// tables were loaded, and firmware has numbered the buses.
fn probe_mcfg(dev: &'static Device) -> Result<(), ProbeError> {
    let acpi = dx_acpi::Acpi::get().ok_or(ProbeError::Firmware)?;
    for region in acpi.ecam_regions().map_err(|_| ProbeError::Firmware)? {
        bus::enumerate(dev, region.segment, region.first_bus, region.last_bus, None)
            .map_err(|_| ProbeError::InitFailed)?;
    }
    Ok(())
}

driver! {
    name: "pci-ecam",
    matches: [Match::Fdt("pci-host-ecam-generic")],
    probe: probe_fdt,
}

driver! {
    name: "pci-mcfg",
    matches: [Match::AcpiTable("MCFG")],
    probe: probe_mcfg,
}
