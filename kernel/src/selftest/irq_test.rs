//! Boot-time exercise of the interrupt service.

use core::sync::atomic::{AtomicU32, Ordering};

use hal::arch::cpu;
use hal::runtime::interrupts::{self, Irq, IrqError, IrqStatus};

const TAG_A: usize = 0xA11C_E000;
const TAG_B: usize = 0xB0B0_0000;

static A_CALLS: AtomicU32 = AtomicU32::new(0);
static B_CALLS: AtomicU32 = AtomicU32::new(0);
static BAD_TAG: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);

/// Counts when the handler that owns it is dropped.
struct DropCounter;

impl Drop for DropCounter {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

fn handler_a(_irq: Irq, tag: usize) -> IrqStatus {
    if tag != TAG_A {
        BAD_TAG.fetch_add(1, Ordering::Relaxed);
    }
    A_CALLS.fetch_add(1, Ordering::Relaxed);
    IrqStatus::Handled
}

/// Shares the line and declines the interrupt, as a handler for a different
/// device on the same line would.
fn handler_b(_irq: Irq, tag: usize) -> IrqStatus {
    if tag != TAG_B {
        BAD_TAG.fetch_add(1, Ordering::Relaxed);
    }
    B_CALLS.fetch_add(1, Ordering::Relaxed);
    IrqStatus::NotMine
}

fn fail(_: IrqError) -> &'static str {
    "interrupt service call failed"
}

/// Raises the software interrupt and waits (bounded) for `counter` to reach `expected`.
fn raise_and_wait(irq: Irq, counter: &AtomicU32, expected: u32) -> Result<(), &'static str> {
    interrupts::raise_self(irq).map_err(fail)?;
    for _ in 0..50_000_000u32 {
        if counter.load(Ordering::Relaxed) >= expected {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("software interrupt never arrived")
}

pub fn run() -> Result<(), &'static str> {
    A_CALLS.store(0, Ordering::Release);
    B_CALLS.store(0, Ordering::Release);
    BAD_TAG.store(0, Ordering::Release);
    DROPPED.store(0, Ordering::Relaxed);

    let irq = interrupts::software_irq(0).ok_or("controller has no software interrupts")?;

    // `a` owns a value that counts its own drop: unregistering must drop the
    // handler. `b` captures a tag, which must arrive intact.
    let counter = DropCounter;
    let a = interrupts::register(irq, move |irq| {
        let _owned = &counter;
        handler_a(irq, TAG_A)
    })
    .map_err(fail)?;
    let b = interrupts::register(irq, |irq| handler_b(irq, TAG_B)).map_err(fail)?;
    interrupts::enable(irq).map_err(fail)?;

    let was_enabled = cpu::irqs_enabled();
    cpu::irq_enable();

    let result = (|| {
        raise_and_wait(irq, &A_CALLS, 1)?;
        // A second one proves end-of-interrupt was signalled correctly.
        raise_and_wait(irq, &A_CALLS, 2)?;
        if B_CALLS.load(Ordering::Relaxed) != A_CALLS.load(Ordering::Relaxed) {
            return Err("shared line did not call every handler");
        }
        if BAD_TAG.load(Ordering::Relaxed) != 0 {
            return Err("handler saw the wrong captured value");
        }
        if DROPPED.load(Ordering::Relaxed) != 0 {
            return Err("a registered handler was dropped early");
        }
        Ok(())
    })();

    // Unregister both, then check the line is really cut off. A further
    // software interrupt now reaches nobody (it is counted as unhandled).
    interrupts::unregister(a).map_err(fail)?;
    interrupts::unregister(b).map_err(fail)?;
    let unhandled_before = interrupts::unhandled_count();
    let calls_before = A_CALLS.load(Ordering::Relaxed);
    let _ = interrupts::raise_self(irq);
    for _ in 0..50_000_000u32 {
        if interrupts::unhandled_count() != unhandled_before {
            break;
        }
        core::hint::spin_loop();
    }
    let after = (interrupts::unhandled_count() != unhandled_before
        && A_CALLS.load(Ordering::Relaxed) == calls_before)
        .then_some(())
        .ok_or("handler still called after unregister");

    let dropped = (DROPPED.load(Ordering::Relaxed) == 1).then_some(()).ok_or("unregister did not drop the handler");

    if !was_enabled {
        cpu::irq_disable();
    }
    result.and(dropped).and(after)
}
