//! The local APIC timer as the event timer behind the interrupt-driven timers.
//!
//! It counts down at a rate nobody tells us, so it is calibrated once against
//! the TSC clock ([`crate::arch::timer`]). The APIC driver ([`super::apic`])
//! owns the hardware; this only programs its timer.

use core::sync::atomic::{AtomicU64, Ordering};

use super::apic;
use crate::arch::{cpu, timer};
use crate::device::class::event_timer::EventTimer;
use crate::runtime::interrupts::Irq;
use crate::runtime::timer::ns_to_ticks;

/// Ticks per second of the local APIC timer (after its divider); 0 until calibrated.
static LAPIC_TIMER_HZ: AtomicU64 = AtomicU64::new(0);

/// How long the local APIC timer is measured against the TSC.
const LAPIC_CALIBRATION_US: u64 = 10_000;

/// The local APIC's timer as the event timer.
pub struct LapicTimer;

impl EventTimer for LapicTimer {
    /// Calibrates the local APIC timer against the TSC and leaves it stopped.
    /// Returns the interrupt it raises, or `None` if the APIC is not running
    /// or its timer does not count.
    fn init(&self) -> Option<Irq> {
        let state = cpu::irq_save();

        // Counting but masked, so the measurement cannot raise an interrupt.
        apic::lapic_timer_program(u32::MAX, true);
        timer::delay_us(LAPIC_CALIBRATION_US);
        let counted = (u32::MAX - apic::lapic_timer_remaining()) as u64;
        apic::lapic_timer_stop();

        cpu::irq_restore(state);

        if counted == 0 {
            return None;
        }
        LAPIC_TIMER_HZ.store(counted * 1_000_000 / LAPIC_CALIBRATION_US, Ordering::Relaxed);
        Some(apic::LOCAL_TIMER_IRQ)
    }

    /// Fires the timer interrupt when `now_ns()` reaches `deadline_ns`.
    ///
    /// The counter is 32 bits wide, so a far-away deadline is reached in
    /// steps: the interrupt arrives early, finds nothing expired, and the
    /// timer service arms it again for the remainder.
    fn arm(&self, deadline_ns: u64) {
        let hz = LAPIC_TIMER_HZ.load(Ordering::Relaxed);
        let remaining_ns = deadline_ns.saturating_sub(timer::now_ns());
        // At least one tick: zero would mean "stopped".
        let ticks = ns_to_ticks(remaining_ns, hz).clamp(1, u32::MAX as u64) as u32;
        apic::lapic_timer_program(ticks, false);
    }

    fn disarm(&self) {
        apic::lapic_timer_stop();
    }
}
