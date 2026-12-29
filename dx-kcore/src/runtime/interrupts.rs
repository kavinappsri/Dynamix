//! Interrupt service.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicPtr, AtomicU16, AtomicU32, Ordering};
use core::ptr;

pub use dx_base::util::irq::{Claim, CpuId, IpiTarget, Irq, IrqError, IrqSpec, Polarity, Trigger};
use crate::runtime::sched;
use dx_arch::sync::{IrqSpinLock, StaticCell};

/// Controller given to [`install`].
static ACTIVE_CONTROLLER: StaticCell<&'static dyn InterruptController> = StaticCell::uninit();

fn active_controller() -> Option<&'static dyn InterruptController> {
    ACTIVE_CONTROLLER.get().copied()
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

    /// Reserves a message-signalled interrupt.
    fn allocate_message(&self) -> Result<MessageIrq, IrqError> {
        Err(IrqError::Unsupported)
    }

    /// Returns the wiring of ISA line `line` after firmware overrides.
    fn isa_irq(&self, _line: u8) -> Option<IrqSpec> {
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

    /// Triggers the software interrupt `irq` on other cores. The target must
    /// have run [`InterruptController::init_this_cpu`].
    fn raise_on(&self, _irq: Irq, _target: IpiTarget) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }
}

/// Number of interrupt lines the handler table can hold.
pub const MAX_IRQS: usize = 1024;
/// Maximum number of handlers that can be registered across all lines.
pub const MAX_HANDLERS: usize = 64;

const NO_SLOT: u16 = u16::MAX;

/// A handler's verdict on an interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrqStatus {
    /// The handler's device raised the interrupt, and the handler serviced it.
    Handled,
    /// Not this handler's device (only meaningful on a shared line).
    NotMine,
}

/// An interrupt handler, as the table keeps it.
type Handler = Box<dyn Fn(Irq) -> IrqStatus + Send + Sync + 'static>;

/// Handle for a registered interrupt handler.
#[derive(Debug)]
pub struct IrqHandle {
    irq: Irq,
    slot: u16,
}

struct Slot {
    /// Leaked handler pointer, or null if free.
    handler: AtomicPtr<Handler>,
    next: AtomicU16,
}

struct Line {
    head: AtomicU16,
    /// Dispatches currently walking this line, on any core.
    in_flight: AtomicU32,
}

// `dispatch` counts itself in and then reads the list; `unregister` unlinks and
// then reads the count. Each is a store followed by a load, which only `SeqCst`
// keeps in order across cores, so the links and the count all use it.
static SLOTS: [Slot; MAX_HANDLERS] = [const {
    Slot { handler: AtomicPtr::new(ptr::null_mut()), next: AtomicU16::new(NO_SLOT) }
}; MAX_HANDLERS];

static LINES: [Line; MAX_IRQS] = [const {
    Line { head: AtomicU16::new(NO_SLOT), in_flight: AtomicU32::new(0) }
}; MAX_IRQS];

static USED_SLOTS: IrqSpinLock<u64> = IrqSpinLock::new(0);

static UNHANDLED: AtomicU32 = AtomicU32::new(0);
static SPURIOUS: AtomicU32 = AtomicU32::new(0);

const _: () = assert!(MAX_HANDLERS <= 64, "USED_SLOTS is a u64 bitmap");
const _: () = assert!(MAX_HANDLERS < NO_SLOT as usize);

/// Makes `controller` the interrupt controller and initializes it on the
/// calling core. Other cores call [`init_this_cpu`] once they are running.
pub fn install(controller: &'static dyn InterruptController) -> Result<(), IrqError> {
    if active_controller().is_some() {
        return Err(IrqError::AlreadyInitialized);
    }

    ACTIVE_CONTROLLER.get_or_init(|| controller);
    controller.init_this_cpu()
}

pub fn init_this_cpu() -> Result<(), IrqError> {
    controller()?.init_this_cpu()
}

/// Whether an interrupt controller is active.
pub fn is_ready() -> bool {
    active_controller().is_some()
}

fn controller() -> Result<&'static dyn InterruptController, IrqError> {
    active_controller().ok_or(IrqError::NoController)
}

fn check_range(irq: Irq) -> Result<(), IrqError> {
    if irq.0 as usize >= MAX_IRQS {
        return Err(IrqError::OutOfRange);
    }

    #[allow(clippy::collapsible_if)] // false positive
    if let Some(controller) = active_controller() {
        if irq.0 >= controller.irq_count() {
            return Err(IrqError::OutOfRange);
        }
    }
    Ok(())
}

/// Registers `handler` on `irq`. The line stays masked until [`enable`].
pub fn register(irq: Irq, handler: impl Fn(Irq) -> IrqStatus + Send + Sync + 'static) -> Result<IrqHandle, IrqError> {
    check_range(irq)?;
    let handler = Box::into_raw(Box::new(Box::new(handler) as Handler));

    let mut used = USED_SLOTS.lock();
    let slot = (!*used).trailing_zeros() as usize;
    if slot >= MAX_HANDLERS {
        drop(used);
        // SAFETY: `handler` was allocated above and has not been shared.
        drop(unsafe { Box::from_raw(handler) });
        return Err(IrqError::NoFreeSlots);
    }
    *used |= 1 << slot;

    let line = &LINES[irq.0 as usize];
    SLOTS[slot].handler.store(handler, Ordering::Relaxed);
    SLOTS[slot].next.store(line.head.load(Ordering::Relaxed), Ordering::Relaxed);
    line.head.store(slot as u16, Ordering::SeqCst);

    Ok(IrqHandle { irq, slot: slot as u16 })
}

/// Removes and drops a handler after all active dispatches finish.
///
/// Must not be called from a handler of the same line (it would wait for
/// itself).
pub fn unregister(handle: IrqHandle) -> Result<(), IrqError> {
    let line = &LINES[handle.irq.0 as usize];

    {
        let _used = USED_SLOTS.lock();
        let slot = handle.slot;
        let next = SLOTS[slot as usize].next.load(Ordering::Relaxed);

        if line.head.load(Ordering::Relaxed) == slot {
            line.head.store(next, Ordering::SeqCst);
        } else {
            let mut cursor = line.head.load(Ordering::Relaxed);
            loop {
                if cursor == NO_SLOT {
                    return Err(IrqError::NotRegistered);
                }
                let following = SLOTS[cursor as usize].next.load(Ordering::Relaxed);
                if following == slot {
                    SLOTS[cursor as usize].next.store(next, Ordering::SeqCst);
                    break;
                }
                cursor = following;
            }
        }
    }

    // Let active dispatches finish without holding the lock.
    while line.in_flight.load(Ordering::SeqCst) != 0 {
        core::hint::spin_loop();
    }

    // Free the unlinked handler before reusing its slot.
    let handler = SLOTS[handle.slot as usize].handler.swap(ptr::null_mut(), Ordering::Acquire);
    if !handler.is_null() {
        // SAFETY: `register` stored this pointer with `Box::into_raw`. The
        // slot was unlinked and drained above, so this is the last use.
        drop(unsafe { Box::from_raw(handler) });
    }

    let mut used = USED_SLOTS.lock();
    *used &= !(1 << handle.slot);
    Ok(())
}

/// An interrupt raised by a device writing `data` to `address` (PCI MSI).
#[derive(Clone, Copy, Debug)]
pub struct MessageIrq {
    pub irq: Irq,
    /// How to request `irq`.
    pub trigger: Trigger,
    pub polarity: Polarity,
    pub address: u64,
    pub data: u32,
}

/// Reserves a message-signalled interrupt. `Unsupported` if the controller
/// cannot receive them.
pub fn allocate_message() -> Result<MessageIrq, IrqError> {
    controller()?.allocate_message()
}

/// Requests an interrupt by number and configuration.
pub fn request_irq(
    irq: Irq,
    trigger: Trigger,
    polarity: Polarity,
    handler: impl Fn(Irq) -> IrqStatus + Send + Sync + 'static,
) -> Result<IrqHandle, IrqError> {
    let controller = controller()?;
    controller.configure(irq, trigger, polarity)?;
    let handle = register(irq, handler)?;
    if let Err(err) = controller.enable(irq) {
        let _ = unregister(handle);
        return Err(err);
    }
    Ok(handle)
}

/// Unmasks `irq` at the controller.
pub fn enable(irq: Irq) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.enable(irq)
}

/// Masks `irq` at the controller.
pub fn disable(irq: Irq) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.disable(irq)
}

/// Sets how `irq` is signalled. Call before [`enable`].
pub fn configure(irq: Irq, trigger: Trigger, polarity: Polarity) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.configure(irq, trigger, polarity)
}

/// Routes `irq` to `cpu` if the controller supports it.
pub fn set_affinity(irq: Irq, cpu: CpuId) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.set_affinity(irq, cpu)
}

/// Returns the supported interrupt number for software line `n` (0..16).
pub fn software_irq(n: u8) -> Option<Irq> {
    active_controller()?.software_irq(n)
}

/// Triggers `irq` on this core. Interrupts and the line must be enabled.
pub fn raise_self(irq: Irq) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.raise_self(irq)
}

/// Triggers `irq` on `target`. The line must be enabled on that core, and the
/// target online.
pub fn raise_on(irq: Irq, target: IpiTarget) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.raise_on(irq, target)
}

/// Returns the wiring for legacy ISA line `line` (0..16), including firmware
/// overrides, or `None` if ISA interrupts are unavailable.
pub fn isa_irq(line: u8) -> Option<IrqSpec> {
    active_controller()?.isa_irq(line)
}

/// Calls handlers registered on `irq`, or returns `None` if there are none.
pub fn dispatch(irq: Irq) -> Option<IrqStatus> {
    let line = LINES.get(irq.0 as usize)?;

    line.in_flight.fetch_add(1, Ordering::SeqCst);
    let mut cursor = line.head.load(Ordering::SeqCst);
    let mut any = false;
    let mut handled = false;

    while cursor != NO_SLOT {
        let slot = &SLOTS[cursor as usize];
        let handler = slot.handler.load(Ordering::Relaxed);
        cursor = slot.next.load(Ordering::SeqCst);

        // SAFETY: `register` publishes the handler before linking the slot.
        // The handler cannot be freed or the slot reused while `in_flight` is
        // nonzero; `unregister` waits for all dispatches to finish.
        let handler = unsafe { &*handler };
        any = true;
        if handler(irq) == IrqStatus::Handled {
            handled = true;
        }
    }
    line.in_flight.fetch_sub(1, Ordering::Release);

    match (any, handled) {
        (false, _) => None,
        (true, true) => Some(IrqStatus::Handled),
        (true, false) => Some(IrqStatus::NotMine),
    }
}

/// Handles an interrupt after architecture entry saves the context.
///
/// `cpu_vector` is the CPU vector (x86), or `None` when the controller claims
/// interrupts directly (GIC), in which case pending interrupts are drained.
pub fn handle_interrupt(cpu_vector: Option<u32>) {
    let entered = sched::irq_enter();
    dispatch_pending(cpu_vector);
    sched::irq_exit(entered);
}

fn dispatch_pending(cpu_vector: Option<u32>) {
    let Some(controller) = active_controller() else { return };

    loop {
        let Some(claim) = controller.acknowledge(cpu_vector) else {
            SPURIOUS.fetch_add(1, Ordering::Relaxed);
            return;
        };

        if dispatch(claim.irq).is_none() {
            // Mask unhandled lines to stop level-triggered interrupts firing again.
            UNHANDLED.fetch_add(1, Ordering::Relaxed);
            let _ = controller.disable(claim.irq);
        }
        controller.end_of_interrupt(claim);

        if cpu_vector.is_some() {
            return;
        }
    }
}

/// Count of interrupts with no registered handler.
pub fn unhandled_count() -> u32 {
    UNHANDLED.load(Ordering::Relaxed)
}

/// Count of spurious interrupts reported by the controller.
pub fn spurious_count() -> u32 {
    SPURIOUS.load(Ordering::Relaxed)
}