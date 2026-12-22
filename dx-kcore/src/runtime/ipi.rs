//! Inter-processor interrupts

use core::sync::atomic::{AtomicUsize, Ordering};

use dx_arch::arch::{cpu, mmu, percpu};
use dx_arch::sync::SpinLock;
use crate::runtime::interrupts::{self, CpuId, IpiTarget, Irq, IrqError, IrqStatus};
use crate::runtime::sched;

const RESCHEDULE_LINE: u8 = 15;
const STOP_LINE: u8 = 14;
/// Invalidates a range of the TLB.
const TLB_LINE: u8 = 13;

/// How long [`stop_others`] waits for the other CPUs, in spins.
const STOP_SPIN_LIMIT: u32 = 1_000_000;

/// CPUs that have acted on a stop request.
static STOPPED: AtomicUsize = AtomicUsize::new(0);

/// The one TLB shootdown in flight.
static SHOOTDOWN: SpinLock<()> = SpinLock::new(());
static SHOOTDOWN_START: AtomicUsize = AtomicUsize::new(0);
static SHOOTDOWN_LEN: AtomicUsize = AtomicUsize::new(0);
static PENDING_ACKS: AtomicUsize = AtomicUsize::new(0);

fn line(n: u8) -> Result<Irq, IrqError> {
    interrupts::software_irq(n).ok_or(IrqError::Unsupported)
}

/// Registers the IPI handlers, which every CPU shares, and enables the lines
/// on the calling (boot) CPU. Call after the interrupt controller is set up.
pub fn init() -> Result<(), IrqError> {
    interrupts::register(line(RESCHEDULE_LINE)?, |_| {
        if let Some(header) = percpu::current() {
            header.need_resched.store(true, Ordering::Release);
        }
        IrqStatus::Handled
    })?;
    interrupts::register(line(STOP_LINE)?, |_| {
        STOPPED.fetch_add(1, Ordering::AcqRel);
        cpu::hlt_frvr()
    })?;
    interrupts::register(line(TLB_LINE)?, |_| {
        mmu::flush_local(SHOOTDOWN_START.load(Ordering::Acquire), SHOOTDOWN_LEN.load(Ordering::Acquire));
        PENDING_ACKS.fetch_sub(1, Ordering::AcqRel);
        IrqStatus::Handled
    })?;
    mmu::set_tlb_shootdown_hook(tlb_shootdown);
    init_this_cpu()
}

/// Enables the IPI lines on the calling CPU, once its controller interface
/// is initialized.
pub fn init_this_cpu() -> Result<(), IrqError> {
    interrupts::enable(line(RESCHEDULE_LINE)?)?;
    interrupts::enable(line(STOP_LINE)?)?;
    interrupts::enable(line(TLB_LINE)?)
}

/// Asks `target` to reschedule. It does so on its way out of the interrupt.
pub fn reschedule(target: CpuId) -> Result<(), IrqError> {
    interrupts::raise_on(line(RESCHEDULE_LINE)?, IpiTarget::Cpu(target))
}

/// Invalidates `[start, start + len)` in every other CPU's TLB, and returns
/// once all of them have. The caller has already flushed its own.
///
/// Must run with interrupts enabled: another CPU doing the same would
/// otherwise wait forever for an acknowledgement this CPU cannot give.
fn tlb_shootdown(start: usize, len: usize) {
    let others = sched::online_cpus().saturating_sub(1);
    if others == 0 {
        return;
    }
    debug_assert!(cpu::irqs_enabled(), "TLB shootdown with interrupts masked");

    let _serial = SHOOTDOWN.lock();
    SHOOTDOWN_START.store(start, Ordering::Release);
    SHOOTDOWN_LEN.store(len, Ordering::Release);
    PENDING_ACKS.store(others, Ordering::Release);
    // A CPU left with a stale translation could map memory with the wrong
    // cache type, so failing to reach the others is not survivable.
    if let Err(err) = line(TLB_LINE).and_then(|irq| interrupts::raise_on(irq, IpiTarget::AllOthers)) {
        panic!("TLB shootdown failed: {err}");
    }
    while PENDING_ACKS.load(Ordering::Acquire) != 0 {
        core::hint::spin_loop();
    }
}

/// Halts every other CPU, for a fatal fault. Gives up on CPUs that do not
/// respond (they have interrupts masked), so the caller can always carry on.
pub fn stop_others() {
    let Ok(stop) = line(STOP_LINE) else { return };
    let others = sched::online_cpus().saturating_sub(1);
    if others == 0 || interrupts::raise_on(stop, IpiTarget::AllOthers).is_err() {
        return;
    }
    for _ in 0..STOP_SPIN_LIMIT {
        if STOPPED.load(Ordering::Acquire) >= others {
            return;
        }
        core::hint::spin_loop();
    }
}
