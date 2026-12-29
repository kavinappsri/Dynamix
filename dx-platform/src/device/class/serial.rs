//! Registry of bound serial ports.
//!
//! The [`Serial`] trait belongs to [`dx_kcore::runtime::console`]; it is
//! re-exported here for drivers.

use alloc::boxed::Box;

use crate::device::Device;
use crate::device::registry::{Class, Entry};
pub use dx_kcore::runtime::console::{Serial, SerialWriter};
use dx_kcore::runtime::console;
use dx_base::util::append_list::Iter;

static SERIALS: Class<dyn Serial> = Class::new();

/// The firmware-selected console port, or the first bound port.
pub fn primary() -> Option<&'static dyn Serial> {
    SERIALS.primary()
}

/// Bound serial ports, in registration order.
pub fn iter() -> Iter<Entry<dyn Serial>> {
    SERIALS.iter()
}

/// Makes `entry` the console.
pub fn prefer(entry: &'static Entry<dyn Serial>) {
    SERIALS.prefer(entry);
    console::set(&entry.handle);
}

/// Registers the serial port started on `device` by a driver's probe.
pub fn register(device: &'static Device, uart: impl Serial + 'static) -> &'static dyn Serial {
    let uart = Box::leak(Box::new(uart));
    register_static(device, uart);
    uart
}

/// Registers a port the driver keeps its own reference to.
pub fn register_static(device: &'static Device, uart: &'static dyn Serial) {
    let entry = SERIALS.register(device, uart);
    console::set_default(&entry.handle);
}
