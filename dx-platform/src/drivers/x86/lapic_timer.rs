//! Local APIC event timer, calibrated against the TSC.
//! Hardware setup is handled by [`super::apic`].

use core::sync::atomic::{AtomicU64, Ordering};

use super::apic;
use dx_arch::arch::{cpu, timer};
use crate::device::class::event_timer::EventTimer;
use dx_kcore::runtime::interrupts::Irq;
use dx_base::util::ticks::ns_to_ticks;

/// Calibrated ticks per second; zero until initialized.
static LAPIC_TIMER_HZ: AtomicU64 = AtomicU64::new(0);

/// Calibration interval against the TSC, in microseconds.
const LAPIC_CALIBRATION_US: u64 = 10_000;

/// The local APIC's timer as the event timer.
pub struct LapicTimer;

impl EventTimer for LapicTimer {
    /// Calibrates and stops the timer; returns `None` if it does not count.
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

    /// Arms the timer for `deadline_ns`, splitting deadlines beyond its 32-bit range.
    fn arm(&self, deadline_ns: u64) {
        let hz = LAPIC_TIMER_HZ.load(Ordering::Relaxed);
        let remaining_ns = deadline_ns.saturating_sub(timer::now_ns());
        // Zero stops the timer, so arm for at least one tick.
        let ticks = ns_to_ticks(remaining_ns, hz).clamp(1, u32::MAX as u64) as u32;
        apic::lapic_timer_program(ticks, false);
    }

    fn disarm(&self) {
        apic::lapic_timer_stop();
    }
}
