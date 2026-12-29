//! Registry of bound interrupt controllers.
//!
//! The controller trait and its types belong to [`dx_kcore::runtime::interrupts`];
//! they are re-exported here for drivers.

use alloc::boxed::Box;

use crate::device::Device;
use crate::device::registry::{Class, Entry};
pub use dx_kcore::runtime::interrupts::{
    Claim, CpuId, InterruptController, IpiTarget, Irq, IrqError, IrqSpec, MessageIrq, Polarity, Trigger,
};
use dx_base::util::append_list::Iter;

static CONTROLLERS: Class<dyn InterruptController> = Class::new();

/// Bound interrupt controllers, in registration order.
pub fn iter() -> Iter<Entry<dyn InterruptController>> {
    CONTROLLERS.iter()
}

/// The first bound interrupt controller.
pub fn primary() -> Option<&'static dyn InterruptController> {
    CONTROLLERS.primary()
}

/// Registers the controller started on `device` by a driver's probe.
pub fn register(
    device: &'static Device,
    controller: impl InterruptController + 'static,
) -> &'static dyn InterruptController {
    let controller: &'static dyn InterruptController = Box::leak(Box::new(controller));
    CONTROLLERS.register(device, controller);
    controller
}

/// Registers a controller already stored statically and used by architecture code.
pub fn register_static(device: &'static Device, controller: &'static dyn InterruptController) {
    CONTROLLERS.register(device, controller);
}
