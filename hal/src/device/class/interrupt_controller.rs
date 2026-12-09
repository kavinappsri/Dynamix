//! Interrupt controller interface.

use crate::util::error::impl_error;
use alloc::boxed::Box;

use crate::device::Device;
use crate::util::registry::{Class, Entry, Iter};

static CONTROLLERS: Class<dyn InterruptController> = Class::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Irq(pub u32);

impl Irq {
    #[inline]
    pub const fn number(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CpuId(pub u32);

impl CpuId {
    pub const BOOT: CpuId = CpuId(0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Edge,
    Level,
}

/// Signal level or edge direction that asserts the interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polarity {
    ActiveHigh,
    ActiveLow,
}

/// An interrupt line and its signalling mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IrqSpec {
    pub irq: Irq,
    pub trigger: Trigger,
    pub polarity: Polarity,
}

/// An interrupt claimed by the controller, to be completed after service.
#[derive(Clone, Copy, Debug)]
pub struct Claim {
    pub irq: Irq,
    /// Controller-private acknowledge value, needed to complete the interrupt.
    pub raw: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrqError {
    /// The interrupt number is outside what the controller supports.
    OutOfRange,
    /// The controller (or this interrupt) cannot do what was asked.
    Unsupported,
    /// No interrupt controller was found or initialised.
    NoController,
    /// The interrupt service is already initialised.
    AlreadyInitialized,
    /// The handler table is full.
    NoFreeSlots,
    /// No such registration.
    NotRegistered,
    /// Out of interrupt vectors (x86).
    NoFreeVectors,
    /// The controller hardware did not respond as expected.
    InitFailed,
}

impl_error!(IrqError {
    Self::OutOfRange => "interrupt number out of range",
    Self::Unsupported => "not supported by the interrupt controller",
    Self::NoController => "no interrupt controller",
    Self::AlreadyInitialized => "the interrupt service is already initialized",
    Self::NoFreeSlots => "no free handler slots",
    Self::NotRegistered => "no such handler registration",
    Self::NoFreeVectors => "out of interrupt vectors",
    Self::InitFailed => "the interrupt controller did not respond",
});

/// How a legacy ISA line is wired on this machine.
#[derive(Clone, Copy, Debug)]
pub struct IrqConfig {
    pub irq: Irq,
    pub trigger: Trigger,
    pub polarity: Polarity,
}

/// An interrupt controller.
pub trait InterruptController: Sync {
    /// One past the highest interrupt number this controller handles.
    fn irq_count(&self) -> u32;

    /// Initializes this core's controller state.
    fn init_this_cpu(&self) -> Result<(), IrqError>;

    /// Unmasks `irq` at the controller.
    fn enable(&self, irq: Irq) -> Result<(), IrqError>;

    /// Masks `irq` at the controller.
    fn disable(&self, irq: Irq) -> Result<(), IrqError>;

    /// Sets how `irq` is signalled. Call before enabling it.
    fn configure(&self, irq: Irq, trigger: Trigger, polarity: Polarity) -> Result<(), IrqError>;

    /// Decodes an `interrupts` entry using this controller's cell format.
    /// Controllers not named by device-tree nodes may leave this unsupported.
    fn translate(&self, _cells: &[u32]) -> Result<IrqSpec, IrqError> {
        Err(IrqError::Unsupported)
    }

    /// Returns the wiring of ISA line `line` after firmware overrides.
    fn isa_irq(&self, _line: u8) -> Option<IrqConfig> {
        None
    }

    /// Routes `irq` to `cpu`, if supported.
    fn set_affinity(&self, _irq: Irq, _cpu: CpuId) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }

    /// Acknowledges the interrupt delivered to this core. `None` means
    /// spurious; do not send an end-of-interrupt.
    ///
    /// `cpu_vector` is set when the CPU, rather than the controller, reports the vector.
    fn acknowledge(&self, cpu_vector: Option<u32>) -> Option<Claim>;

    /// Tells the controller the interrupt in `claim` has been serviced.
    fn end_of_interrupt(&self, claim: Claim);

    /// Returns the interrupt number for software-triggered line `n`, if available.
    fn software_irq(&self, n: u8) -> Option<Irq>;

    /// Triggers the software interrupt `irq` on the calling core.
    fn raise_self(&self, irq: Irq) -> Result<(), IrqError>;
}

/// Bound interrupt controllers, in registration order.
pub fn iter() -> Iter<Entry<dyn InterruptController>> {
    CONTROLLERS.iter()
}

/// The first bound interrupt controller.
pub fn primary() -> Option<&'static dyn InterruptController> {
    CONTROLLERS.primary()
}

/// Registers the controller started on `device` by a driver's probe.
pub fn register(
    device: &'static Device,
    controller: impl InterruptController + 'static,
) -> &'static dyn InterruptController {
    let controller: &'static dyn InterruptController = Box::leak(Box::new(controller));
    CONTROLLERS.register(device, controller);
    controller
}

/// Registers a controller already stored statically and used by architecture code.
pub fn register_static(device: &'static Device, controller: &'static dyn InterruptController) {
    CONTROLLERS.register(device, controller);
}
