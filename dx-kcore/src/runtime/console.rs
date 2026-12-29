//! The console serial port, shared by the kernel log and fault reports.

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

/// A `dyn Serial` pointer is two words, too wide for one atomic, so this holds a
/// pointer to a `'static` slot containing it.
static CONSOLE: AtomicPtr<&'static dyn Serial> = AtomicPtr::new(ptr::null_mut());

/// Makes `serial` the console, replacing any earlier choice.
pub fn set(serial: &'static &'static dyn Serial) {
    CONSOLE.store(ptr::from_ref(serial).cast_mut(), Ordering::Release);
}

/// Makes `serial` the console unless one was already chosen.
pub fn set_default(serial: &'static &'static dyn Serial) {
    // Losing the exchange means a console was already chosen.
    let _ = CONSOLE.compare_exchange(
        ptr::null_mut(),
        ptr::from_ref(serial).cast_mut(),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

/// The console, if one was chosen.
#[inline]
pub fn get() -> Option<&'static dyn Serial> {
    // SAFETY: `CONSOLE` holds null or a pointer made from a `'static` reference,
    // and nothing writes through it.
    unsafe { CONSOLE.load(Ordering::Acquire).as_ref() }.copied()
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
