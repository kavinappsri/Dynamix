//! Firmware-described devices and driver binding.
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use dx_base::firmware::boot_info::HardwareDescription;
use dx_base::mem::addr::{PhysRange, VirtAddr};
use dx_arch::arch::mmu;
use dx_kcore::runtime::interrupts::{self, Irq, IrqError, IrqHandle, IrqStatus};
use dx_base::util::mmio::Mmio;
use dx_base::util::append_list::AppendList;
use dx_arch::sync::SpinLock;

pub mod class;
mod hardware;
pub mod driver;
pub mod provider;
pub mod registry;
pub mod pci;

mod acpi;
mod console;
mod fdt;
mod probe;

pub use class::interrupt_controller::IrqSpec;
pub use driver::ProbeError;
pub use hardware::{HardwareError, describe, enable, load};
pub use fdt::FdtLink;

pub use probe::Report;

/// Identifies a device for as long as the kernel runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(u32);

impl DeviceId {
    pub const fn number(self) -> u32 {
        self.0
    }
}

/// A window of x86 I/O ports, as the firmware described it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoPorts {
    base: u16,
    count: u16,
}

impl IoPorts {
    pub(crate) const fn new(base: u16, count: u16) -> Self {
        Self { base, count }
    }

    pub const fn base(self) -> u16 {
        self.base
    }

    pub const fn count(self) -> u16 {
        self.count
    }
}

/// One thing a device uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    /// A memory-mapped register window, in CPU physical addresses.
    Mem(PhysRange),
    /// A window of x86 I/O ports.
    Io(IoPorts),
    /// An ACPI interrupt in controller numbering. Device-tree interrupts are
    /// decoded on request by [`Device::irq`].
    Irq(IrqSpec),
}

/// A register window mapped as device memory. Only [`Device::mem`] creates one.
#[derive(Clone, Copy, Debug)]
pub struct DeviceMem {
    range: PhysRange,
    base: VirtAddr,
}

impl DeviceMem {
    /// Where the window is in physical memory.
    pub const fn range(&self) -> PhysRange {
        self.range
    }

    /// Where the CPU accesses it.
    pub const fn base(&self) -> VirtAddr {
        self.base
    }

    pub const fn len(&self) -> usize {
        self.range.len()
    }

    pub const fn is_empty(&self) -> bool {
        self.range.is_empty()
    }

    /// Creates an MMIO handle for this window.
    pub fn mmio(&self) -> Mmio {
        // SAFETY: this firmware-described window was mapped as device memory when created.
        unsafe { Mmio::new(self.base.as_usize()) }
    }
}

/// A device-tree node and its inherited interrupt parent.
#[derive(Clone, Copy)]
pub struct FdtOrigin {
    node: dx_base::firmware::dtb::Node<'static>,
    /// The phandle in effect as `interrupt-parent` for this node.
    interrupt_parent: Option<u32>,
}

/// Where a device came from, with that firmware's own handle for it.
#[derive(Clone, Copy)]
pub enum Origin {
    Fdt(FdtOrigin),
    /// An entry in the ACPI namespace.
    Acpi(dx_acpi::Device),
    /// Hardware described by an ACPI table; the table signature is its ID.
    AcpiTable,
    /// Announced by another device's driver because firmware did not describe it.
    Spawned { by: &'static Device },
    /// A function found by enumerating a PCI bus, below the bridge `upstream`.
    Pci { function: &'static pci::PciFunction, upstream: &'static Device },
}

/// How far a device is on its way to having a driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not probed yet.
    Pending,
    /// No driver in this kernel matches it.
    NoDriver,
    /// This driver needs something that was not there; tried again later.
    Deferred(&'static str),
    /// Every matching driver failed; this is the last one's error.
    Failed(&'static str, ProbeError),
    /// This driver took it.
    Bound(&'static str),
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            State::Pending => f.write_str("pending"),
            State::NoDriver => f.write_str("no driver"),
            State::Deferred(driver) => write!(f, "{driver}: waiting for a dependency"),
            State::Failed(driver, error) => write!(f, "{driver}: {error}"),
            State::Bound(driver) => write!(f, "bound to {driver}"),
        }
    }
}

/// A device the firmware describes.
pub struct Device {
    id: DeviceId,
    name: String,
    ids: Vec<String>,
    origin: Origin,
    resources: SpinLock<Option<&'static [Resource]>>,
    state: SpinLock<State>,
}

impl Device {
    fn new(name: String, ids: Vec<String>, origin: Origin, resources: Option<Vec<Resource>>) -> Device {
        static NEXT_ID: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
        let id = DeviceId(NEXT_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed));
        Device {
            id,
            name,
            ids,
            origin,
            resources: SpinLock::new(resources.map(|list| &*Box::leak(list.into_boxed_slice()))),
            state: SpinLock::new(State::Pending),
        }
    }

    pub fn id(&self) -> DeviceId {
        self.id
    }

    /// Device-tree node name or ACPI `_HID`, for logs.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Device identifiers, most specific first.
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The device tree node, if the device came from one.
    pub fn fdt(&self) -> Option<&dx_base::firmware::dtb::Node<'static>> {
        match &self.origin {
            Origin::Fdt(origin) => Some(&origin.node),
            Origin::Acpi(_) | Origin::AcpiTable => None,
            Origin::Spawned { .. } | Origin::Pci { .. } => None,
        }
    }

    /// The PCI function, if the device is one.
    pub fn pci(&self) -> Option<&'static pci::PciFunction> {
        match self.origin {
            Origin::Pci { function, .. } => Some(function),
            _ => None,
        }
    }

    /// The ACPI namespace entry, if the device came from there.
    pub fn acpi(&self) -> Option<&dx_acpi::Device> {
        match &self.origin {
            Origin::Acpi(device) => Some(device),
            Origin::Fdt(_) | Origin::AcpiTable | Origin::Spawned { .. } | Origin::Pci { .. } => None,
        }
    }

    pub fn state(&self) -> State {
        *self.state.lock()
    }

    fn set_state(&self, state: State) {
        *self.state.lock() = state;
    }

    /// Device resources. ACPI `_CRS` is evaluated on first access.
    pub fn resources(&self) -> Result<&'static [Resource], ProbeError> {
        // Copied out so the lock is not held while firmware code runs: AML may
        // allocate, sleep or take its own locks.
        let cached = *self.resources.lock();
        if let Some(list) = cached {
            return Ok(list);
        }

        let loaded = match &self.origin {
            Origin::Fdt(_) => Vec::new(),
            Origin::Acpi(device) => acpi::load_resources(device).map_err(|_| ProbeError::Firmware)?,
            Origin::AcpiTable => Vec::new(),
            Origin::Spawned { .. } | Origin::Pci { .. } => Vec::new(),
        };
        // Another caller may have loaded them meanwhile; the first list wins.
        let loaded = loaded.into_boxed_slice();
        Ok(*self.resources.lock().get_or_insert_with(|| Box::leak(loaded)))
    }

    /// Maps the `index`th memory window as device memory.
    pub fn mem(&self, index: usize) -> Result<DeviceMem, ProbeError> {
        let range = self
            .resources()?
            .iter()
            .filter_map(|resource| match resource {
                Resource::Mem(range) => Some(*range),
                _ => None,
            })
            .nth(index)
            .ok_or(ProbeError::MissingResource)?;

        let base = mmu::map_device(range).map_err(|_| ProbeError::MappingFailed)?;
        Ok(DeviceMem { range, base })
    }

    /// Maps the described memory window at physical address `base`.
    pub fn mem_at(&self, base: usize) -> Result<DeviceMem, ProbeError> {
        let range = self
            .resources()?
            .iter()
            .find_map(|resource| match resource {
                Resource::Mem(range) if range.start().as_usize() == base => Some(*range),
                _ => None,
            })
            .ok_or(ProbeError::MissingResource)?;

        let base = mmu::map_device(range).map_err(|_| ProbeError::MappingFailed)?;
        Ok(DeviceMem { range, base })
    }

    /// Returns the `index`th I/O port window.
    pub fn io(&self, index: usize) -> Result<IoPorts, ProbeError> {
        self.resources()?
            .iter()
            .filter_map(|resource| match resource {
                Resource::Io(ports) => Some(*ports),
                _ => None,
            })
            .nth(index)
            .ok_or(ProbeError::MissingResource)
    }

    /// The device this one hangs off: its spawner, or the bridge above it.
    pub fn parent(&self) -> Option<&'static Device> {
        match &self.origin {
            Origin::Spawned { by } => Some(by),
            Origin::Pci { upstream, .. } => Some(upstream),
            _ => None,
        }
    }

    /// Announces a device not described by firmware, with IDs and resources for driver matching.
    pub fn spawn(&'static self, name: &str, ids: &[&str], resources: &[Resource]) -> &'static Device {
        register(Device::new(
            String::from(name),
            ids.iter().map(|id| String::from(*id)).collect(),
            Origin::Spawned { by: self },
            Some(resources.to_vec()),
        ))
    }

    /// Announces a device unless one with `ids[0]` already exists, in which case it is returned.
    /// Probing is single-threaded, so the check cannot race.
    pub fn spawn_once(&'static self, name: &str, ids: &[&str], resources: &[Resource]) -> &'static Device {
        let existing = ids
            .first()
            .and_then(|wanted| devices().find(|device| device.ids().iter().any(|id| id == wanted)));
        match existing {
            Some(existing) => existing,
            None => self.spawn(name, ids, resources),
        }
    }

    /// Resolves the named device-tree provider link.
    pub fn fdt_link(&self, link: &FdtLink, name: &str) -> Result<&'static Device, ProbeError> {
        #[allow(irrefutable_let_patterns)]
        if let Origin::Fdt(origin) = &self.origin {
            return fdt::link(origin, link, name);
        }
        Err(ProbeError::MissingResource)
    }

    /// Resolves the `index`th ACPI `_DEP` entry.
    /// Returns [`ProbeError::MissingResource`] if absent or non-ACPI, and
    /// [`ProbeError::NotPresent`] if no device was enumerated for it.
    pub fn acpi_dependency(&self, index: usize) -> Result<&'static Device, ProbeError> {
        let Origin::Acpi(device) = &self.origin else {
            return Err(ProbeError::MissingResource);
        };
        let dependencies = match device.dependencies() {
            Ok(list) => list,
            Err(dx_acpi::AcpiError::NotFound) => return Err(ProbeError::MissingResource),
            Err(_) => return Err(ProbeError::Firmware),
        };
        let wanted = dependencies.get(index).ok_or(ProbeError::MissingResource)?;
        devices()
            .find(|candidate| matches!(candidate.origin(), Origin::Acpi(device) if device == wanted))
            .ok_or(ProbeError::NotPresent)
    }

    /// The `index`th interrupt in its controller's numbering.
    ///
    /// Device-tree specifiers are decoded by the controller; [`ProbeError::Defer`]
    /// means its driver has not bound yet.
    pub fn irq(&self, index: usize) -> Result<IrqSpec, ProbeError> {
        #[allow(irrefutable_let_patterns)]
        if let Origin::Fdt(origin) = &self.origin {
            return fdt::irq(origin, index);
        }

        self.resources()?
            .iter()
            .filter_map(|resource| match resource {
                Resource::Irq(spec) => Some(*spec),
                _ => None,
            })
            .nth(index)
            .ok_or(ProbeError::MissingResource)
    }

    /// Configures and enables the device's `index`th interrupt from firmware data.
    ///
    /// Returns [`IrqError::NoController`] if no controller is bound.
    pub fn request_irq(
        &self,
        index: usize,
        handler: impl Fn(Irq) -> IrqStatus + Send + Sync + 'static,
    ) -> Result<IrqHandle, IrqError> {
        let spec = self.irq(index).map_err(|error| match error {
            ProbeError::Defer => IrqError::NoController,
            _ => IrqError::Unsupported,
        })?;
        interrupts::request_irq(spec.irq, spec.trigger, spec.polarity, handler)
    }
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Device").field("id", &self.id).field("name", &self.name).field("ids", &self.ids).finish()
    }
}

static DEVICES: AppendList<&'static Device> = AppendList::new();

/// Devices found at boot, in enumeration order.
pub fn devices() -> impl Iterator<Item = &'static Device> {
    DEVICES.iter().copied()
}

/// Adds a device to the registry.
fn register(device: Device) -> &'static Device {
    let device: &'static Device = Box::leak(Box::new(device));
    DEVICES.push(device);
    device
}

/// Enumerates devices and probes drivers. Call once after [`load`].
pub fn init(hardware: &HardwareDescription<'static>) -> Result<Report, HardwareError> {
    match hardware {
        HardwareDescription::Fdt(dtb) => fdt::enumerate(dtb),
        HardwareDescription::Acpi(_) => acpi::enumerate()?,
    }
    let report = probe::probe_all();
    console::select(hardware);
    Ok(report)
}
