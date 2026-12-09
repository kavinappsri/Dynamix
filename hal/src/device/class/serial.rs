//! Serial device interface.

use alloc::boxed::Box;

use crate::device::Device;
use crate::util::registry::{Class, Entry, Iter};

static SERIALS: Class<dyn Serial> = Class::new();

/// A polling serial device.
pub trait Serial: Sync {
    /// Blocks until `byte` has been transmitted.
    fn write_byte(&self, byte: u8);

    /// Blocks until a byte has been received.
    fn read_byte(&self) -> u8;

    /// Writes a UTF-8 string without allocating.
    fn write_str(&self, value: &str) {
        for byte in value.bytes() {
            self.write_byte(byte);
        }
    }
}

/// Adapts a [`Serial`] device to [`core::fmt::Write`].
pub struct SerialWriter<'a>(pub &'a dyn Serial);

impl core::fmt::Write for SerialWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0.write_str(s);
        Ok(())
    }
}

/// The firmware-selected console port, or the first bound port.
/// Lock-free and allocation-free for use in panic and fault paths.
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
}

/// Registers the serial port started on `device` by a driver's probe.
pub fn register(device: &'static Device, uart: impl Serial + 'static) -> &'static dyn Serial {
    let uart: &'static dyn Serial = Box::leak(Box::new(uart));
    SERIALS.register(device, uart);
    uart
}
