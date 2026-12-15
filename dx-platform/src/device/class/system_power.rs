//! Registry of bound system power controllers.
//!
//! The [`SystemPower`] trait belongs to [`dx_kcore::runtime::power`]; it is
//! re-exported here for drivers.

use alloc::boxed::Box;

use crate::device::Device;
pub use dx_kcore::runtime::power::SystemPower;
use crate::device::registry::{Class, Entry};
use dx_base::util::append_list::Iter;

static SYSTEM_POWER: Class<dyn SystemPower> = Class::new();

/// The first system power controller that was bound, if any.
pub fn primary() -> Option<&'static dyn SystemPower> {
    SYSTEM_POWER.primary()
}

/// Bound system power controllers, in registration order.
pub fn iter() -> Iter<Entry<dyn SystemPower>> {
    SYSTEM_POWER.iter()
}

/// Registers the controller started on `device` by a driver's probe.
pub fn register(device: &'static Device, power: impl SystemPower + 'static) -> &'static dyn SystemPower {
    let power: &'static dyn SystemPower = Box::leak(Box::new(power));
    SYSTEM_POWER.register(device, power);
    dx_kcore::runtime::power::offer_controller(power);
    power
}
