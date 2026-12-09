//! One-shot timer for a free-running clock.

use alloc::boxed::Box;

use crate::device::class::interrupt_controller::Irq;
use crate::device::Device;
use crate::util::registry::{Class, Entry, Iter};

static EVENT_TIMERS: Class<dyn EventTimer> = Class::new();

pub trait EventTimer: Sync {
    /// Initializes disarmed and returns its interrupt, or `None` if unavailable.
    /// Called by [`crate::runtime::timer::init`] after interrupts are ready.
    fn init(&self) -> Option<Irq>;

    /// Replaces the current deadline; a past deadline fires immediately.
    fn arm(&self, deadline_ns: u64);

    /// Stops the timer and clears its interrupt.
    fn disarm(&self);
}

/// The first event timer that was bound, if any.
pub fn primary() -> Option<&'static dyn EventTimer> {
    EVENT_TIMERS.primary()
}

/// Every event timer that was bound, in the order they were bound.
pub fn iter() -> Iter<Entry<dyn EventTimer>> {
    EVENT_TIMERS.iter()
}

/// Called by a driver's probe to hand over the timer it started on `device`.
pub fn register(device: &'static Device, timer: impl EventTimer + 'static) -> &'static dyn EventTimer {
    let timer: &'static dyn EventTimer = Box::leak(Box::new(timer));
    EVENT_TIMERS.register(device, timer);
    timer
}
