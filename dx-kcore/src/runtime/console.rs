//! The console serial port, shared by the kernel log and fault reports.

use alloc::boxed::Box;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use dx_arch::sync::IrqSpinLock;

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

struct Slot(&'static dyn Serial);

static CONSOLE: AtomicPtr<Slot> = AtomicPtr::new(ptr::null_mut());

/// Makes `serial` the console, replacing any earlier choice.
pub fn set(serial: &'static dyn Serial) {
    // One small allocation per choice, which happens once or twice at boot. It
    // is never freed, because readers may still hold the old slot.
    let slot = Box::into_raw(Box::new(Slot(serial)));
    CONSOLE.store(slot, Ordering::Release);
}

/// Makes `serial` the console unless one was already chosen.
pub fn set_default(serial: &'static dyn Serial) {
    if CONSOLE.load(Ordering::Acquire).is_null() {
        let slot = Box::into_raw(Box::new(Slot(serial)));
        if CONSOLE
            .compare_exchange(ptr::null_mut(), slot, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            // SAFETY: `slot` came from `Box::into_raw` above and was never published.
            drop(unsafe { Box::from_raw(slot) });
        }
    }
}

/// The console, if one was chosen.
#[inline]
pub fn get() -> Option<&'static dyn Serial> {
    // SAFETY: `CONSOLE` holds null or a pointer leaked from a `Box` by `set` or
    // `set_default`, which is never freed.
    unsafe { CONSOLE.load(Ordering::Acquire).as_ref() }.map(|slot| slot.0)
}

/// Serializes [`with_exclusive`] users.
static OUTPUT: IrqSpinLock<()> = IrqSpinLock::new(());

/// Runs `write` with the console to itself, so that other CPUs' output cannot
/// appear in the middle of it. Returns `None` if there is no console.
pub fn with_exclusive<R>(write: impl FnOnce(&'static dyn Serial) -> R) -> Option<R> {
    let serial = get()?;
    let _output = OUTPUT.lock();
    Some(write(serial))
}
