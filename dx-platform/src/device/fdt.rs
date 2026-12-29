//! Device-tree devices and their resources. `reg` windows are translated through parent buses;
//! buses without CPU-addressable children provide no memory windows.

use alloc::string::String;
use alloc::vec::Vec;

use super::{Device, FdtOrigin, Origin, Resource, devices, register};
use crate::device::driver::ProbeError;
use crate::device::class::interrupt_controller::{self, IrqSpec};
use dx_base::mem::addr::{PhysAddr, PhysRange};
use super::pci::Window;
use dx_base::firmware::dtb::{Dtb, Node};

pub(super) fn enumerate(dtb: &Dtb<'static>) {
    dtb.walk(|walked| {
        // The root describes the board, not a device.
        if walked.depth() == 0 || !walked.is_enabled() {
            return;
        }

        let node = walked.node();
        let ids: Vec<String> = node.compatible().map(String::from).collect();
        if ids.is_empty() {
            return;
        }

        let mut resources = Vec::new();
        let mut addressable = true;
        let readable = walked.for_each_reg(|base, size| {
            if size == 0 {
                return;
            }
            // A 32-bit kernel cannot reach windows above 4 GiB.
            match (usize::try_from(base), usize::try_from(size)) {
                (Ok(base), Ok(size)) => resources.push(Resource::Mem(PhysRange::new(PhysAddr::new(base), size))),
                _ => addressable = false,
            }
        });
        // Dropped as a whole, so the remaining windows keep their indices.
        if !readable || !addressable {
            resources.clear();
        }

        register(Device::new(String::from(node.name()), ids, Origin::Fdt(FdtOrigin { node, interrupt_parent: walked.interrupt_parent() }), Some(resources)));
    });
}

/// The widest interrupt specifier read (`#interrupt-cells`).
const MAX_INTERRUPT_CELLS: usize = 8;

/// Resolves an `interrupts` entry through its bound interrupt controller.
pub(super) fn irq(origin: &FdtOrigin, index: usize) -> Result<IrqSpec, ProbeError> {
    let node = origin.node;
    let interrupts = node.property("interrupts").ok_or(ProbeError::MissingResource)?;
    let phandle = origin.interrupt_parent.ok_or(ProbeError::Firmware)?;
    let parent = node.dtb().find_phandle(phandle).ok_or(ProbeError::Firmware)?;

    let cells = parent
        .property("#interrupt-cells")
        .and_then(|prop| prop.as_u32())
        .ok_or(ProbeError::Firmware)? as usize;
    if cells == 0 || cells > MAX_INTERRUPT_CELLS {
        return Err(ProbeError::Firmware);
    }

    let entry = interrupts
        .value()
        .get(index * cells * 4..(index + 1) * cells * 4)
        .ok_or(ProbeError::MissingResource)?;
    let mut words = [0u32; MAX_INTERRUPT_CELLS];
    for (index, word) in words.iter_mut().enumerate().take(cells) {
        let at = index * 4;
        *word = u32::from_be_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]]);
    }

    translate(&parent, &words[..cells])
}

/// Decodes a specifier for the interrupt controller at `parent`.
fn translate(parent: &Node<'_>, cells: &[u32]) -> Result<IrqSpec, ProbeError> {
    let controller = interrupt_controller::iter()
        .find(|bound| bound.device.fdt().is_some_and(|candidate| candidate.offset() == parent.offset()))
        .ok_or(ProbeError::Defer)?;
    controller.handle.translate(cells).map_err(|_| ProbeError::Firmware)
}

fn be32(bytes: &[u8], word: usize) -> Option<u32> {
    let raw = bytes.get(word * 4..word * 4 + 4)?;
    Some(u32::from_be_bytes(raw.try_into().ok()?))
}

/// A memory window of a PCI host bridge, from its `ranges`.
pub(super) fn pci_windows(origin: &FdtOrigin) -> Vec<Window> {
    let mut windows = Vec::new();
    let offset = origin.node.offset();
    origin.node.dtb().walk(|walked| {
        if walked.node().offset() != offset {
            return;
        }
        walked.for_each_range(|child, cpu, len| {
            // `phys.hi` holds the space code; 0b01 is I/O, which is not used here.
            let (Some(high), Some(middle), Some(low)) = (be32(child, 0), be32(child, 1), be32(child, 2)) else {
                return;
            };
            let space = (high >> 24) & 0b11;
            if space >= 0b10 {
                let pci = u64::from(middle) << 32 | u64::from(low);
                windows.push(Window { pci, cpu, len, below_4g: space == 0b10 });
            }
        });
    });
    windows
}

/// Routes `pin` (1 for INTA) of the function at `unit` (`bus<<16 | devfn<<8`) on
/// the host's root bus, through `interrupt-map`.
pub(super) fn pci_irq(origin: &FdtOrigin, unit: u32, pin: u8) -> Result<IrqSpec, ProbeError> {
    let node = origin.node;
    let property = |name| node.property(name).map(|property| property.value()).ok_or(ProbeError::MissingResource);
    let map = property("interrupt-map")?;
    let mask = property("interrupt-map-mask")?;
    let unit_mask = be32(mask, 0).ok_or(ProbeError::Firmware)?;
    let pin_mask = be32(mask, 3).ok_or(ProbeError::Firmware)?;

    // Each entry: 3 address cells, 1 pin cell, the parent's phandle, then a
    // unit address and specifier sized by that parent.
    let mut at = 0;
    while let (Some(child), Some(child_pin), Some(phandle)) = (be32(map, at), be32(map, at + 3), be32(map, at + 4)) {
        let parent = node.dtb().find_phandle(phandle).ok_or(ProbeError::Firmware)?;
        let count = |name| parent.property(name).and_then(|property| property.as_u32());
        let address_cells = count("#address-cells").unwrap_or(0) as usize;
        let cells = count("#interrupt-cells").ok_or(ProbeError::Firmware)? as usize;
        if cells == 0 || cells > MAX_INTERRUPT_CELLS {
            return Err(ProbeError::Firmware);
        }
        let specifier = at + 5 + address_cells;
        if child & unit_mask == unit & unit_mask && child_pin & pin_mask == u32::from(pin) & pin_mask {
            let mut words = [0u32; MAX_INTERRUPT_CELLS];
            for (index, word) in words.iter_mut().enumerate().take(cells) {
                *word = be32(map, specifier + index).ok_or(ProbeError::Firmware)?;
            }
            return translate(&parent, &words[..cells]);
        }
        at = specifier + cells;
    }
    Err(ProbeError::MissingResource)
}


pub struct FdtLink {
    property: &'static str,
    cells: &'static str,
    names: &'static str,
}

impl FdtLink {
    /// `clocks = <&cru 5>` with `clock-names`.
    pub const CLOCKS: FdtLink = FdtLink { property: "clocks", cells: "#clock-cells", names: "clock-names" };
    /// `power-domains = <&pd 2>` with `power-domain-names`.
    pub const POWER_DOMAINS: FdtLink =
        FdtLink { property: "power-domains", cells: "#power-domain-cells", names: "power-domain-names" };

    /// Any other `<phandle cells...>` list a binding defines.
    pub const fn new(property: &'static str, cells: &'static str, names: &'static str) -> FdtLink {
        FdtLink { property, cells, names }
    }
}

/// Finds the device the `name`d entry of `link` points at.
pub(super) fn link(origin: &FdtOrigin, link: &FdtLink, name: &str) -> Result<&'static Device, ProbeError> {
    let node = origin.node;
    let names = node.property(link.names).ok_or(ProbeError::MissingResource)?;
    let wanted = names
        .value()
        .split(|byte| *byte == 0)
        .filter(|string| !string.is_empty())
        .position(|string| string == name.as_bytes())
        .ok_or(ProbeError::MissingResource)?;

    let entries = node.property(link.property).ok_or(ProbeError::MissingResource)?.value();
    let word = |index: usize| -> Option<u32> {
        let raw = entries.get(index * 4..index * 4 + 4)?;
        Some(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]))
    };

    let mut at = 0;
    for entry in 0.. {
        let phandle = word(at).ok_or(ProbeError::MissingResource)?;
        let provider = node.dtb().find_phandle(phandle).ok_or(ProbeError::Firmware)?;
        if entry == wanted {
            return devices()
                .find(|device| device.fdt().is_some_and(|candidate| candidate.offset() == provider.offset()))
                .ok_or(ProbeError::NotPresent);
        }
        let cells = provider
            .property(link.cells)
            .and_then(|prop| prop.as_u32())
            .ok_or(ProbeError::Firmware)? as usize;
        at += 1 + cells;
    }
    unreachable!("the loop only ends by returning")
}
