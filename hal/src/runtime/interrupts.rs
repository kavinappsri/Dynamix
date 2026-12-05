//! The interrupt service
//!
//! Handlers run with interrupts masked on their core, so they have to be
//! short and non-blocking. Allocating is possible (the heap masks interrupts
//! too) but not a good idea. A handler may run on any core at the same time as
//! itself, hence `Sync`: state it changes belongs in atomics or a lock.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicPtr, AtomicU16, AtomicU32, Ordering};
use core::ptr;

pub use crate::device::class::interrupt_controller::{
    Claim, CpuId, InterruptController, Irq, IrqConfig, IrqError, Polarity, Trigger,
};
use crate::device::driver::ProbeError;
use crate::device::class::interrupt_controller;
use crate::device::Device;
use crate::runtime::sched;
use crate::util::sync::{IrqSpinLock, StaticCell};

/// The controller selected by [`init`]. Fixed from then on, even if more
/// controllers are bound later.
static ACTIVE_CONTROLLER: StaticCell<&'static dyn InterruptController> = StaticCell::uninit();

fn active_controller() -> Option<&'static dyn InterruptController> {
    ACTIVE_CONTROLLER.get().copied()
}

/// Highest interrupt number the handler table can hold, plus one.
pub const MAX_IRQS: usize = 1024;
/// Handlers that can be registered at once, across all lines.
pub const MAX_HANDLERS: usize = 64;

const NO_SLOT: u16 = u16::MAX;

/// A handler's verdict on an interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrqStatus {
    /// The device behind this handler raised the interrupt, and it was serviced.
    Handled,
    /// Not this handler's device (only meaningful on a shared line).
    NotMine,
}

/// An interrupt handler, as the table keeps it.
type Handler = Box<dyn Fn(Irq) -> IrqStatus + Send + Sync + 'static>;

/// A registered handler; pass to [`unregister`] to remove it.
#[derive(Debug)]
pub struct IrqHandle {
    irq: Irq,
    slot: u16,
}

struct Slot {
    /// A leaked `Box<Handler>` (boxed again, so the pointer is thin), or null
    /// for a free slot.
    handler: AtomicPtr<Handler>,
    next: AtomicU16,
}

struct Line {
    head: AtomicU16,
    /// Dispatches currently walking this line, on any core.
    in_flight: AtomicU32,
}

static SLOTS: [Slot; MAX_HANDLERS] = [const {
    Slot { handler: AtomicPtr::new(ptr::null_mut()), next: AtomicU16::new(NO_SLOT) }
}; MAX_HANDLERS];

static LINES: [Line; MAX_IRQS] = [const {
    Line { head: AtomicU16::new(NO_SLOT), in_flight: AtomicU32::new(0) }
}; MAX_IRQS];

/// Which of [`SLOTS`] are taken. Only touched under the lock.
static USED_SLOTS: IrqSpinLock<u64> = IrqSpinLock::new(0);

/// Interrupts that arrived on a line nobody had registered a handler for.
static UNHANDLED: AtomicU32 = AtomicU32::new(0);
/// Times the controller reported nothing pending when an interrupt arrived.
static SPURIOUS: AtomicU32 = AtomicU32::new(0);

const _: () = assert!(MAX_HANDLERS <= 64, "USED_SLOTS is a u64 bitmap");
const _: () = assert!(MAX_HANDLERS < NO_SLOT as usize);

// -------------------------------- Bring Up --------------------------------

/// Picks the interrupt controller to use and initializes it on this CPU.
///
/// The controller's driver was probed with the rest of the devices
/// ([`crate::device::init`]), so run this after that.
pub fn init() -> Result<(), IrqError> {
    if active_controller().is_some() {
        return Err(IrqError::AlreadyInitialized);
    }

    let controller = interrupt_controller::primary().ok_or(IrqError::NoController)?;
    ACTIVE_CONTROLLER.get_or_init(|| controller);
    controller.init_this_cpu()
}

pub fn init_this_cpu() -> Result<(), IrqError> {
    controller()?.init_this_cpu()
}

/// Whether [`init`] has found a controller.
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

    #[allow(clippy::collapsible_if)] //false positive
    if let Some(controller) = active_controller() {
        if irq.0 >= controller.irq_count() {
            return Err(IrqError::OutOfRange);
        }
    }
    Ok(())
}

// -------------------------------- Registration --------------------------------

/// Adds `handler` to `irq`. The line stays masked until [`enable`] is called.
///
/// The handler is dropped when it is [`unregister`]ed.
pub fn register(irq: Irq, handler: impl Fn(Irq) -> IrqStatus + Send + Sync + 'static) -> Result<IrqHandle, IrqError> {
    check_range(irq)?;
    // Allocate before taking the lock.
    let handler = Box::into_raw(Box::new(Box::new(handler) as Handler));

    let mut used = USED_SLOTS.lock();
    let slot = (!*used).trailing_zeros() as usize;
    if slot >= MAX_HANDLERS {
        drop(used);
        // SAFETY: allocated just above and not shared with anyone yet.
        drop(unsafe { Box::from_raw(handler) });
        return Err(IrqError::NoFreeSlots);
    }
    *used |= 1 << slot;

    let line = &LINES[irq.0 as usize];
    SLOTS[slot].handler.store(handler, Ordering::Relaxed);
    SLOTS[slot].next.store(line.head.load(Ordering::Relaxed), Ordering::Relaxed);
    // Publishes the slot's fields to any core walking the line.
    line.head.store(slot as u16, Ordering::Release);

    Ok(IrqHandle { irq, slot: slot as u16 })
}

/// Removes a handler and drops it. When this returns, the handler is not
/// running on any core and will not be called again.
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
            line.head.store(next, Ordering::Release);
        } else {
            let mut cursor = line.head.load(Ordering::Relaxed);
            loop {
                if cursor == NO_SLOT {
                    return Err(IrqError::NotRegistered);
                }
                let following = SLOTS[cursor as usize].next.load(Ordering::Relaxed);
                if following == slot {
                    SLOTS[cursor as usize].next.store(next, Ordering::Release);
                    break;
                }
                cursor = following;
            }
        }
    }

    // Unlinked: new dispatches cannot reach the slot, so wait out the ones
    // that already can. (Lock released: a dispatch must not be stuck behind it.)
    while line.in_flight.load(Ordering::Acquire) != 0 {
        core::hint::spin_loop();
    }

    // Nothing can reach the handler any more; free it before the slot is
    // handed out again. Its destructor runs outside the lock.
    let handler = SLOTS[handle.slot as usize].handler.swap(ptr::null_mut(), Ordering::Acquire);
    if !handler.is_null() {
        // SAFETY: stored by `register` from `Box::into_raw`, and the slot was
        // unlinked and drained above, so this is the last use.
        drop(unsafe { Box::from_raw(handler) });
    }

    let mut used = USED_SLOTS.lock();
    *used &= !(1 << handle.slot);
    Ok(())
}

/// Hooks `handler` to the `index`th interrupt of `device`, programs the
/// line the way the firmware says it is wired, and enables it: the usual
/// sequence for a driver.
///
/// A driver whose interrupt controller has not bound yet gets
/// [`IrqError::NoController`]; probe it again later (return
/// [`ProbeError::Defer`]).
pub fn request(
    device: &Device,
    index: usize,
    handler: impl Fn(Irq) -> IrqStatus + Send + Sync + 'static,
) -> Result<IrqHandle, IrqError> {
    let spec = device.irq(index).map_err(|error| match error {
        ProbeError::Defer => IrqError::NoController,
        _ => IrqError::Unsupported,
    })?;
    request_irq(spec.irq, spec.trigger, spec.polarity, handler)
}

/// Like [`request`], for a line the caller already knows by number.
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

// -------------------------------- Line Control --------------------------------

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

/// Routes `irq` to `cpu`, where the controller can.
pub fn set_affinity(irq: Irq, cpu: CpuId) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.set_affinity(irq, cpu)
}

/// The interrupt number of software line `n` (0..16), if the controller has it.
pub fn software_irq(n: u8) -> Option<Irq> {
    active_controller()?.software_irq(n)
}

// Triggers software interrupt `irq` on the calling core. Interrupts still
/// have to be enabled on the core (and the line registered and enabled) for
/// the handler to run.
pub fn raise_self(irq: Irq) -> Result<(), IrqError> {
    check_range(irq)?;
    controller()?.raise_self(irq)
}

/// How legacy ISA line `line` (0..16) is wired on this machine, after any
/// firmware overrides. `None` on machines without ISA interrupts.
pub fn isa_irq(line: u8) -> Option<IrqConfig> {
    active_controller()?.isa_irq(line)
}

// -------------------------------- Dispatch --------------------------------

/// Calls every handler registered on `irq`. `None` means there was no handler.
pub fn dispatch(irq: Irq) -> Option<IrqStatus> {
    let line = LINES.get(irq.0 as usize)?;

    line.in_flight.fetch_add(1, Ordering::Acquire);
    let mut cursor = line.head.load(Ordering::Acquire);
    let mut any = false;
    let mut handled = false;

    while cursor != NO_SLOT {
        let slot = &SLOTS[cursor as usize];
        let handler = slot.handler.load(Ordering::Relaxed);
        cursor = slot.next.load(Ordering::Acquire);

        // SAFETY: published by `register` before the slot was linked in, and
        // neither freed nor recycled while `in_flight` is nonzero
        // (`unregister` waits for it).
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

/// What the architecture entry code calls once it has saved the interrupted
/// context: asks the controller what fired, runs its handlers, signals end of
/// interrupt.
///
/// `cpu_vector` is the vector the CPU reported (x86), or `None` where the
/// controller identifies the interrupt itself (the GIC), in which case this
/// drains every pending interrupt before returning.
pub fn handle_interrupt(cpu_vector: Option<u32>) {
    let entered = sched::irq_enter();
    dispatch_pending(cpu_vector);
    // After the controller has been told the interrupt is over: this is where
    // the scheduler may switch to another task. The interrupted one resumes
    // here later and returns from the interrupt as usual.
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
            // Nobody is listening. Mask it, or a level-triggered line would
            // fire again the instant it is acknowledged.
            UNHANDLED.fetch_add(1, Ordering::Relaxed);
            let _ = controller.disable(claim.irq);
        }
        controller.end_of_interrupt(claim);

        if cpu_vector.is_some() {
            return;
        }
    }
}

/// Interrupts that fired with no handler registered (the line was masked).
pub fn unhandled_count() -> u32 {
    UNHANDLED.load(Ordering::Relaxed)
}

/// Interrupts the controller reported nothing pending for.
pub fn spurious_count() -> u32 {
    SPURIOUS.load(Ordering::Relaxed)
}