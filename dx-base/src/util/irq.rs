//! Interrupt vocabulary shared by firmware parsing, drivers and the interrupt service.

use crate::util::error::impl_error;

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

    /// The CPU number as an index into per-CPU tables.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// The most CPUs the kernel supports. Per-CPU tables are sized with it, and
/// affinity masks are `u64`s.
pub const MAX_CPUS: usize = 32;

/// Where a software interrupt is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpiTarget {
    /// One CPU.
    Cpu(CpuId),
    /// Every CPU but the sender.
    AllOthers,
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
    OutOfRange,
    Unsupported,
    NoController,
    AlreadyInitialized,
    NoFreeSlots,
    NotRegistered,
    NoFreeVectors,
    InitFailed,
    CpuOffline,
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
    Self::CpuOffline => "the target CPU is not online",
});

/// legacy ISA line wiring
#[derive(Clone, Copy, Debug)]
pub struct IrqConfig {
    pub irq: Irq,
    pub trigger: Trigger,
    pub polarity: Polarity,
}
