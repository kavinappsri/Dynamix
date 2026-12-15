//! Registry of bound event timers.
//!
//! The [`EventTimer`] trait belongs to [`dx_kcore::runtime::timer`]; it is
//! re-exported here for drivers.

use alloc::boxed::Box;

pub use dx_kcore::runtime::timer::EventTimer;
use crate::device::Device;
use crate::device::registry::{Class, Entry};
use dx_base::util::append_list::Iter;

static EVENT_TIMERS: Class<dyn EventTimer> = Class::new();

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
    dx_kcore::runtime::timer::offer_event_source(timer);
    timer
}
