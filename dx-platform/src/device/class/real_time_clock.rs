//! Registry of bound real-time clocks.
//!
//! The [`RealTimeClock`] trait belongs to [`dx_kcore::runtime::clock`]; it is
//! re-exported here for drivers.

use alloc::boxed::Box;

use crate::device::Device;
use crate::device::registry::Class;
pub use dx_kcore::runtime::clock::RealTimeClock;

static CLOCKS: Class<dyn RealTimeClock> = Class::new();

/// Registers the clock started on `device` by a driver's probe.
pub fn register(device: &'static Device, clock: impl RealTimeClock + 'static) {
    let clock: &'static dyn RealTimeClock = Box::leak(Box::new(clock));
    CLOCKS.register(device, clock);
    dx_kcore::runtime::clock::offer_clock(clock);
}
