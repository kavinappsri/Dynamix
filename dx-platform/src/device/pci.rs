//! PCI functions as devices: enumeration below a host bridge.
//!
//! Each function becomes a [`Device`] whose parent is the bridge above it, with
//! the ids `pci:vvvv:dddd`, `class:ccsspp` and `class:ccss`, in hex.
//!
//! Without firmware (a device-tree host whose BARs are all zero) memory BARs and
//! bridge windows are assigned during the walk. Drivers use [`Device::pci_bar`],
//! [`Device::pci_enable`] and [`Device::pci_request_irq`].
//!
//! TODO: I/O BARs, INTx on ACPI machines (`_PRT`), MSI on
//! ARM (needs the ITS), ARI, and ACPI root buses that no bridge leads to.

use alloc::boxed::Box;
use alloc::format;
use alloc::vec::Vec;

use super::{Device, DeviceMem, Origin, fdt, register};
use crate::device::driver::ProbeError;
use dx_arch::arch::mmu;
use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::util::mmio::Mmio;
use dx_kcore::runtime::interrupts::{self, Irq, IrqStatus};
use dx_kcore::runtime::klog::{self, Level, Source};
use dx_kcore::runtime::pci::{self, Address};

static LOG: Source = Source::new("pci");

// Configuration header
const VENDOR: u16 = 0x00;
const DEVICE: u16 = 0x02;
const COMMAND: u16 = 0x04;
const REVISION: u16 = 0x08;
const HEADER_TYPE: u16 = 0x0E;
const BAR0: u16 = 0x10;
const PRIMARY_BUS: u16 = 0x18;
const SECONDARY_BUS: u16 = 0x19;
const SUBORDINATE_BUS: u16 = 0x1A;
const STATUS: u16 = 0x06;
const IO_BASE: u16 = 0x1C;
const IO_LIMIT: u16 = 0x1D;
const MEMORY_BASE: u16 = 0x20;
const MEMORY_LIMIT: u16 = 0x22;
const PREFETCH_BASE: u16 = 0x24;
const PREFETCH_LIMIT: u16 = 0x26;
const PREFETCH_BASE_UPPER: u16 = 0x28;
const PREFETCH_LIMIT_UPPER: u16 = 0x2C;
const IO_UPPER: u16 = 0x30;
const CAPABILITIES: u16 = 0x34;
const INTERRUPT_PIN: u16 = 0x3D;

const COMMAND_MEMORY: u16 = 1 << 1;
const COMMAND_MASTER: u16 = 1 << 2;
const COMMAND_INTX_DISABLE: u16 = 1 << 10;
const STATUS_CAPABILITIES: u16 = 1 << 4;

const CAPABILITY_MSI: u8 = 0x05;
const MSI_ENABLE: u16 = 1;
/// How many messages the function may send, as a power of two.
const MSI_MULTIPLE: u16 = 0b111 << 4;
const MSI_64BIT: u16 = 1 << 7;
const MSI_MASKABLE: u16 = 1 << 8;
const CAPABILITY_MSIX: u8 = 0x11;
const MSIX_ENABLE: u16 = 1 << 15;
const MSIX_FUNCTION_MASK: u16 = 1 << 14;
/// Bridge windows are multiples of this.
const BRIDGE_GRANULE: u64 = 1 << 20;

/// I/O and memory decoding.
const COMMAND_DECODE: u16 = 0b11;
const HEADER_MULTIFUNCTION: u8 = 1 << 7;
const HEADER_BRIDGE: u8 = 1;
const NO_VENDOR: u16 = 0xFFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarSpace {
    Io,
    Memory32,
    /// Takes this BAR register and the next.
    Memory64,
}

/// A base address register that is implemented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub space: BarSpace,
    pub prefetchable: bool,
    /// In PCI bus addresses; 0 if nothing has assigned one.
    pub address: u64,
    pub size: u64,
    /// Where the CPU reaches an assigned memory BAR.
    pub cpu: Option<u64>,
}

/// Memory space a host bridge forwards: `pci..pci+len` appears to the CPU at `cpu`.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub pci: u64,
    pub cpu: u64,
    pub len: u64,
    /// The window for 32-bit, non-prefetchable accesses.
    pub below_4g: bool,
}

/// What enumeration read about a function.
#[derive(Clone, Copy, Debug)]
pub struct PciFunction {
    pub address: Address,
    pub vendor: u16,
    pub device: u16,
    /// Base class, subclass and programming interface, as `0xccsspp`.
    pub class: u32,
    pub revision: u8,
    /// By BAR index; the upper half of a 64-bit BAR is `None`.
    pub bars: [Option<Bar>; 6],
}

/// Writes all ones to the BAR register at `offset` and returns what it held and
/// which bits stuck.
fn probe_register(address: Address, offset: u16) -> Result<(u32, u32), pci::Error> {
    let original = pci::read32(address, offset)?;
    pci::write32(address, offset, u32::MAX)?;
    let mask = pci::read32(address, offset);
    pci::write32(address, offset, original)?;
    Ok((original, mask?))
}

/// Decodes the BAR at `index` of `count`.
fn size_bar(address: Address, index: usize, count: usize) -> Result<Option<Bar>, pci::Error> {
    let offset = BAR0 + index as u16 * 4;
    let (low, low_mask) = probe_register(address, offset)?;
    if low_mask == 0 {
        return Ok(None);
    }

    if low & 1 != 0 {
        // Devices may leave the upper half of an I/O BAR unimplemented.
        let mask = (low_mask & !0x3) | if low_mask >> 16 == 0 { 0xFFFF_0000 } else { 0 };
        let size = u64::from(!mask) + 1;
        return Ok(Some(Bar { space: BarSpace::Io, prefetchable: false, address: u64::from(low & !0x3), size, cpu: None }));
    }

    let wide = (low >> 1) & 0b11 == 0b10 && index + 1 < count;
    let (high, high_mask) = if wide { probe_register(address, offset + 4)? } else { (0, u32::MAX) };
    let mask = u64::from(high_mask) << 32 | u64::from(low_mask & !0xF);
    Ok(Some(Bar {
        space: if wide { BarSpace::Memory64 } else { BarSpace::Memory32 },
        prefetchable: low & (1 << 3) != 0,
        address: u64::from(high) << 32 | u64::from(low & !0xF),
        size: !mask + 1,
        cpu: None,
    }))
}

/// Reads the BARs, with decoding off so the probe values are never claimed.
fn read_bars(address: Address, header: u8) -> Result<[Option<Bar>; 6], pci::Error> {
    let count = match header {
        0 => 6,
        HEADER_BRIDGE => 2,
        _ => 0,
    };
    let command = pci::read16(address, COMMAND)?;
    pci::write16(address, COMMAND, command & !COMMAND_DECODE)?;

    let mut bars = [None; 6];
    let mut index = 0;
    let mut result = Ok(());
    while index < count {
        match size_bar(address, index, count) {
            Ok(bar) => {
                bars[index] = bar;
                index += if bar.is_some_and(|bar| bar.space == BarSpace::Memory64) { 2 } else { 1 };
            }
            Err(error) => {
                result = Err(error);
                break;
            }
        }
    }
    pci::write16(address, COMMAND, command)?;
    result.map(|()| bars)
}

/// Addresses still free in a window being handed out.
struct Allocator {
    next: u64,
    end: u64,
}

impl Allocator {
    /// Takes `size` bytes, naturally aligned, and at least a page apart so that
    /// no two functions share one.
    fn take(&mut self, size: u64) -> Option<u64> {
        let start = self.next.checked_next_multiple_of(size.max(0x1000))?;
        let end = start.checked_add(size)?;
        (end <= self.end).then(|| {
            self.next = end;
            start
        })
    }
}

/// The walk below one host bridge.
struct Scan {
    segment: u16,
    last_bus: u8,
    /// How the host maps memory. `None` if firmware configured everything, and
    /// PCI addresses are CPU addresses.
    windows: Option<Vec<Window>>,
    /// Present if BARs are ours to assign.
    free: Option<Allocator>,
    /// The highest bus number in use.
    highest: u8,
    visited: [bool; 256],
}

impl Scan {
    fn cpu_address(&self, pci: u64, size: u64) -> Option<u64> {
        let Some(windows) = &self.windows else { return Some(pci) };
        windows
            .iter()
            .find(|window| pci >= window.pci && pci - window.pci + size <= window.len)
            .map(|window| pci - window.pci + window.cpu)
    }

    /// Gives memory BARs an address if that is our job, and notes where the CPU
    /// sees them.
    fn place_bars(&mut self, address: Address, bars: &mut [Option<Bar>; 6]) -> Result<(), pci::Error> {
        for (index, bar) in bars.iter_mut().enumerate() {
            let Some(bar) = bar.as_mut().filter(|bar| bar.space != BarSpace::Io) else { continue };
            if let Some(free) = &mut self.free {
                match free.take(bar.size) {
                    Some(start) => {
                        let offset = BAR0 + index as u16 * 4;
                        pci::write32(address, offset, start as u32)?;
                        if bar.space == BarSpace::Memory64 {
                            pci::write32(address, offset + 4, (start >> 32) as u32)?;
                        }
                        bar.address = start;
                    }
                    None => klog::log(
                        &LOG,
                        Level::Warn,
                        format_args!("{address}: no room for BAR {index} ({:#x} bytes)", bar.size),
                    ),
                }
            }
            if bar.address != 0 {
                bar.cpu = self.cpu_address(bar.address, bar.size);
            }
        }
        Ok(())
    }

    fn add(&mut self, address: Address, header: u8, upstream: &'static Device) -> Result<&'static Device, pci::Error> {
        let vendor = pci::read16(address, VENDOR)?;
        let device = pci::read16(address, DEVICE)?;
        let class_revision = pci::read32(address, REVISION)?;
        let class = class_revision >> 8;
        let mut bars = read_bars(address, header)?;
        self.place_bars(address, &mut bars)?;
        let function =
            Box::leak(Box::new(PciFunction { address, vendor, device, class, revision: class_revision as u8, bars }));

        let ids = alloc::vec![
            format!("pci:{vendor:04x}:{device:04x}"),
            format!("class:{class:06x}"),
            format!("class:{:04x}", class >> 8),
        ];
        let origin = Origin::Pci { function, upstream };
        Ok(register(Device::new(format!("{address}"), ids, origin, Some(Vec::new()))))
    }

    /// Sets what `bridge` forwards to the memory handed out in `start..end`.
    fn set_bridge_window(&self, bridge: Address, start: u64, end: u64) -> Result<(), pci::Error> {
        // A base above the limit closes a window.
        let (base, limit) = if end > start {
            (((start >> 16) & 0xFFF0) as u16, (((end - 1) >> 16) & 0xFFF0) as u16)
        } else {
            (0xFFF0, 0)
        };
        pci::write16(bridge, MEMORY_BASE, base)?;
        pci::write16(bridge, MEMORY_LIMIT, limit)?;
        // Prefetchable BARs go in the ordinary window, and no I/O is assigned.
        pci::write16(bridge, PREFETCH_BASE, 0xFFF0)?;
        pci::write16(bridge, PREFETCH_LIMIT, 0)?;
        pci::write32(bridge, PREFETCH_BASE_UPPER, 0)?;
        pci::write32(bridge, PREFETCH_LIMIT_UPPER, 0)?;
        pci::write8(bridge, IO_BASE, 0xF0)?;
        pci::write8(bridge, IO_LIMIT, 0)?;
        pci::write32(bridge, IO_UPPER, 0)?;
        let command = pci::read16(bridge, COMMAND)?;
        pci::write16(bridge, COMMAND, command | COMMAND_MEMORY | COMMAND_MASTER)
    }

    /// Where the next bridge window starts or ends.
    fn align_bridge(&mut self) -> u64 {
        match &mut self.free {
            Some(free) => {
                free.next = free.next.next_multiple_of(BRIDGE_GRANULE);
                free.next
            }
            None => 0,
        }
    }

    /// The functions present on `bus`, with their header type bytes.
    fn functions(&self, bus: u8) -> Vec<(Address, u8)> {
        let mut found = Vec::new();
        for device in 0..32 {
            for function in 0..8 {
                let address = Address { segment: self.segment, bus, device, function };
                let present = pci::read16(address, VENDOR).is_ok_and(|vendor| vendor != NO_VENDOR);
                let header = if present { pci::read8(address, HEADER_TYPE).ok() } else { None };
                if let Some(header) = header {
                    found.push((address, header));
                }
                // Functions 1 to 7 only exist on a multifunction device.
                if function == 0 && !header.is_some_and(|header| header & HEADER_MULTIFUNCTION != 0) {
                    break;
                }
            }
        }
        found
    }

    /// The bus behind `bridge`, if its bus numbers are already set.
    fn configured(&self, bridge: Address) -> Option<(u8, u8)> {
        let secondary = pci::read8(bridge, SECONDARY_BUS).ok()?;
        let subordinate = pci::read8(bridge, SUBORDINATE_BUS).ok()?;
        (secondary > bridge.bus && secondary <= subordinate && secondary <= self.last_bus)
            .then_some((secondary, subordinate))
    }

    fn number_bridge(&mut self, bridge: Address) -> Result<u8, pci::Error> {
        let bus = self.highest + 1;
        self.highest = bus;
        pci::write8(bridge, PRIMARY_BUS, bridge.bus)?;
        pci::write8(bridge, SECONDARY_BUS, bus)?;
        // Everything is forwarded until the walk below says how much there is.
        pci::write8(bridge, SUBORDINATE_BUS, self.last_bus)?;
        Ok(bus)
    }

    fn bus(&mut self, bus: u8, upstream: &'static Device) -> Result<(), pci::Error> {
        if core::mem::replace(&mut self.visited[usize::from(bus)], true) {
            return Ok(());
        }
        let functions = self.functions(bus);
        // New numbers must avoid every range already handed out here.
        for &(address, header) in &functions {
            if header & !HEADER_MULTIFUNCTION == HEADER_BRIDGE
                && let Some((_, subordinate)) = self.configured(address)
            {
                self.highest = self.highest.max(subordinate.min(self.last_bus));
            }
        }

        for (address, header) in functions {
            let header = header & !HEADER_MULTIFUNCTION;
            let device = self.add(address, header, upstream)?;
            if header != HEADER_BRIDGE {
                continue;
            }
            let start = self.align_bridge();
            if let Some((secondary, _)) = self.configured(address) {
                self.bus(secondary, device)?;
            } else if self.windows.is_some() && self.highest < self.last_bus {
                let secondary = self.number_bridge(address)?;
                self.bus(secondary, device)?;
                pci::write8(address, SUBORDINATE_BUS, self.highest)?;
            }
            let end = self.align_bridge();
            if self.free.is_some() {
                self.set_bridge_window(address, start, end)?;
            }
        }
        Ok(())
    }
}

/// Whether something has already given a memory BAR on `bus` an address.
fn firmware_assigned(scan: &Scan, bus: u8) -> bool {
    scan.functions(bus).into_iter().any(|(address, header)| {
        read_bars(address, header & !HEADER_MULTIFUNCTION).is_ok_and(|bars| {
            bars.iter().flatten().any(|bar| bar.space != BarSpace::Io && bar.address != 0)
        })
    })
}

/// Adds a device for every function reachable from `first_bus`. `windows` is
/// `None` where firmware has configured the hierarchy (ACPI).
pub fn enumerate(
    host: &'static Device,
    segment: u16,
    first_bus: u8,
    last_bus: u8,
    windows: Option<Vec<Window>>,
) -> Result<(), pci::Error> {
    let mut scan = Scan { segment, last_bus, windows, free: None, highest: first_bus, visited: [false; 256] };
    if let Some(window) = scan.windows.iter().flatten().find(|window| window.below_4g).copied()
        && !firmware_assigned(&scan, first_bus)
    {
        // Address 0 means unassigned, so it is never handed out.
        let end = (window.pci + window.len).min(1 << 32);
        scan.free = Some(Allocator { next: window.pci.max(0x1000), end });
    }
    scan.bus(first_bus, host)
}

/// The windows a device-tree host bridge forwards.
pub fn host_windows(host: &Device) -> Vec<Window> {
    match &host.origin {
        Origin::Fdt(origin) => fdt::pci_windows(origin),
        _ => Vec::new(),
    }
}

/// How a function's interrupt reaches the CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PciInterrupt {
    /// A shared, level-triggered INTx line.
    Line,
    /// Its own MSI-X message, from table entry 0.
    MessageX,
    /// Its own MSI message, for functions without MSI-X.
    Message,
}

impl Device {
    /// Maps memory BAR `index`.
    pub fn pci_bar(&self, index: usize) -> Result<DeviceMem, ProbeError> {
        let bar = self
            .pci()
            .and_then(|function| function.bars.get(index).copied().flatten())
            .ok_or(ProbeError::MissingResource)?;
        let cpu = bar.cpu.ok_or(ProbeError::MissingResource)?;
        let start = usize::try_from(cpu).map_err(|_| ProbeError::MappingFailed)?;
        let size = usize::try_from(bar.size).map_err(|_| ProbeError::MappingFailed)?;
        let range = PhysRange::new(PhysAddr::new(start), size);
        let base = mmu::map_device(range).map_err(|_| ProbeError::MappingFailed)?;
        Ok(DeviceMem { range, base })
    }

    /// Lets the function answer at its BARs and access memory itself.
    pub fn pci_enable(&self) -> Result<(), ProbeError> {
        let address = self.pci().ok_or(ProbeError::Firmware)?.address;
        let command = pci::read16(address, COMMAND).map_err(|_| ProbeError::InitFailed)?;
        pci::write16(address, COMMAND, command | COMMAND_MEMORY | COMMAND_MASTER)
            .map_err(|_| ProbeError::InitFailed)
    }

    /// Where the capability `id` starts in configuration space.
    pub fn pci_capabilities(&self) -> Vec<(u8, u16)> {
        let mut found = Vec::new();
        let Some(address) = self.pci().map(|function| function.address) else { return found };
        if !pci::read16(address, STATUS).is_ok_and(|status| status & STATUS_CAPABILITIES != 0) {
            return found;
        }
        let mut at = pci::read8(address, CAPABILITIES).unwrap_or(0) & !0b11;
        // Bounded, in case the list loops.
        while at >= 0x40 && found.len() < 48 {
            let Ok(id) = pci::read8(address, u16::from(at)) else { break };
            found.push((id, u16::from(at)));
            at = pci::read8(address, u16::from(at) + 1).unwrap_or(0) & !0b11;
        }
        found
    }

    /// Hooks the function's interrupt: MSI-X or MSI where the controller can
    /// take messages, otherwise its INTx line.
    pub fn pci_request_irq(
        &self,
        handler: impl Fn(Irq) -> IrqStatus + Send + Sync + 'static,
    ) -> Result<PciInterrupt, ProbeError> {
        let address = self.pci().ok_or(ProbeError::Firmware)?.address;
        self.pci_enable()?;
        let msix = self.pci_capabilities().into_iter().find(|&(id, _)| id == CAPABILITY_MSIX);
        if let Some((_, capability)) = msix
            && let Ok(message) = interrupts::allocate_message()
        {
            let config = |_| ProbeError::InitFailed;
            let table = pci::read32(address, capability + 4).map_err(config)?;
            let bar = self.pci_bar((table & 0b111) as usize)?;
            // SAFETY: the offset the capability gives lies inside this BAR.
            let entry = unsafe { Mmio::new(bar.base().as_usize() + (table & !0b111) as usize) };

            interrupts::request_irq(message.irq, message.trigger, message.polarity, handler)
                .map_err(|_| ProbeError::InitFailed)?;
            entry.write32(0, message.address as u32);
            entry.write32(4, (message.address >> 32) as u32);
            entry.write32(8, message.data);
            entry.write32(12, 0); // unmasked

            let control = pci::read16(address, capability + 2).map_err(config)?;
            pci::write16(address, capability + 2, (control | MSIX_ENABLE) & !MSIX_FUNCTION_MASK).map_err(config)?;
            return Ok(PciInterrupt::MessageX);
        }

        let msi = self.pci_capabilities().into_iter().find(|&(id, _)| id == CAPABILITY_MSI);
        if let Some((_, capability)) = msi
            && let Ok(message) = interrupts::allocate_message()
        {
            let config = |_| ProbeError::InitFailed;
            interrupts::request_irq(message.irq, message.trigger, message.polarity, handler)
                .map_err(|_| ProbeError::InitFailed)?;

            let control = pci::read16(address, capability + 2).map_err(config)?;
            pci::write32(address, capability + 4, message.address as u32).map_err(config)?;
            // The data register, and the mask after it, move up for 64-bit.
            let data = if control & MSI_64BIT != 0 {
                pci::write32(address, capability + 8, (message.address >> 32) as u32).map_err(config)?;
                capability + 12
            } else {
                capability + 8
            };
            pci::write16(address, data, message.data as u16).map_err(config)?;
            if control & MSI_MASKABLE != 0 {
                pci::write32(address, data + 4, 0).map_err(config)?;
            }
            pci::write16(address, capability + 2, (control & !MSI_MULTIPLE) | MSI_ENABLE).map_err(config)?;
            return Ok(PciInterrupt::Message);
        }

        let spec = self.pci_line()?;
        interrupts::request_irq(spec.irq, spec.trigger, spec.polarity, handler).map_err(|_| ProbeError::InitFailed)?;
        let command = pci::read16(address, COMMAND).map_err(|_| ProbeError::InitFailed)?;
        pci::write16(address, COMMAND, command & !COMMAND_INTX_DISABLE).map_err(|_| ProbeError::InitFailed)?;
        Ok(PciInterrupt::Line)
    }

    /// The controller input the function's INTx pin is wired to.
    fn pci_line(&self) -> Result<interrupts::IrqSpec, ProbeError> {
        let mut address = self.pci().ok_or(ProbeError::Firmware)?.address;
        let mut pin = pci::read8(address, INTERRUPT_PIN).map_err(|_| ProbeError::InitFailed)?;
        if !(1..=4).contains(&pin) {
            return Err(ProbeError::MissingResource);
        }
        // Each bridge on the way up rotates the pins by the device number.
        let mut node = self.parent().ok_or(ProbeError::Firmware)?;
        while let Some(bridge) = node.pci() {
            pin = (pin - 1 + address.device) % 4 + 1;
            address = bridge.address;
            node = node.parent().ok_or(ProbeError::Firmware)?;
        }
        let Origin::Fdt(host) = &node.origin else { return Err(ProbeError::MissingResource) };
        let unit = u32::from(address.bus) << 16 | u32::from(address.device) << 11 | u32::from(address.function) << 8;
        fdt::pci_irq(host, unit, pin)
    }
}
