//! ARM generic timer event driver. Uses the non-secure physical timer
//! interrupt, which requires the interrupt controller to bind first.

use dx_arch::arch::timer as arch;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::event_timer::{self, EventTimer};
use crate::device::class::interrupt_controller::Irq;
use crate::device::Device;

/// Which entry of `interrupts` is the non-secure physical timer: secure
/// physical, non-secure physical, virtual, hypervisor.
const NON_SECURE_PHYSICAL: usize = 1;

/// The architecture's fixed PPI for the non-secure physical timer, used when
/// the device tree does not say.
const FALLBACK_TIMER_IRQ: Irq = Irq(30);

struct GenericTimer {
    irq: Irq,
}

impl EventTimer for GenericTimer {
    fn init(&self) -> Option<Irq> {
        arch::event_init();
        Some(self.irq)
    }

    fn init_this_cpu(&self) {
        arch::event_init();
    }

    fn arm(&self, deadline_ns: u64) {
        arch::event_arm(deadline_ns);
    }

    fn disarm(&self) {
        arch::event_disarm();
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let irq = match dev.irq(NON_SECURE_PHYSICAL) {
        Ok(spec) => spec.irq,
        Err(ProbeError::Defer) => return Err(ProbeError::Defer),
        // Use the architectural PPI if the device tree omits the IRQ.
        Err(_) => FALLBACK_TIMER_IRQ,
    };
    event_timer::register(dev, GenericTimer { irq });
    Ok(())
}

driver! {
    name: "arm-generic-timer",
    matches: [Match::Fdt("arm,armv8-timer"), Match::Fdt("arm,armv7-timer")],
    probe: probe,
}
