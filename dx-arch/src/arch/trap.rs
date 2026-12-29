use core::fmt::Display;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use super::{cpu, fault};


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultClass {
    Exception,
    Panic,
}


pub struct FaultReport<'a> {
    pub class: FaultClass,
    /// Short fault name.
    pub kind: &'a str,
    /// Human-readable fault cause.
    pub cause: &'a dyn Display,
    /// Faulting instruction address, if available.
    pub pc: Option<usize>,
    /// Faulting memory address, if available.
    pub fault_addr: Option<usize>,
    /// Register dump; each line ends in a newline.
    pub registers: Option<&'a dyn Display>,
    /// Frame pointer starting the backtrace chain, or zero if unknown.
    pub frame_pointer: usize,
    /// Link register, if available.
    pub link_register: Option<usize>,
    /// Stack address used to validate frame pointers before dereferencing.
    pub stack_hint: usize,
    /// Fault code shown on the framebuffer.
    pub code: u8,
}

pub struct TrapHandlers {
    /// An exception that cannot be recovered from. Must not return.
    pub fatal: fn(&FaultReport<'_>) -> !,
    /// A trap worth showing that execution continues after (a breakpoint).
    pub report: fn(&FaultReport<'_>),
    /// An external interrupt. `vector` is the CPU vector where the CPU reports
    /// one, and `None` where the interrupt controller has to be asked.
    pub interrupt: fn(vector: Option<u32>),
}

static HANDLERS: AtomicPtr<TrapHandlers> = AtomicPtr::new(ptr::null_mut());

pub fn set_handlers(handlers: &'static TrapHandlers) {
    HANDLERS.store(ptr::from_ref(handlers).cast_mut(), Ordering::Release);
}

fn handlers() -> Option<&'static TrapHandlers> {
    let handlers = HANDLERS.load(Ordering::Acquire);
    // SAFETY: only `set_handlers` stores here, and it stores a `'static` reference.
    unsafe { handlers.as_ref() }
}

pub(crate) fn fatal(report: &FaultReport<'_>) -> ! {
    match handlers() {
        Some(handlers) => (handlers.fatal)(report),
        None => {
            cpu::irq_disable();
            for byte in b"\nunhandled CPU exception, no trap handler installed\n" {
                fault::emergency_putc(*byte);
            }
            cpu::hlt_frvr()
        }
    }
}

/// Reports a trap that execution continues after
// Only the x86_64 breakpoint handler reports and carries on.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub(crate) fn report(report: &FaultReport<'_>) {
    if let Some(handlers) = handlers() {
        (handlers.report)(report);
    }
}

/// Delivers an external interrupt
pub(crate) fn interrupt(vector: Option<u32>) {
    if let Some(handlers) = handlers() {
        (handlers.interrupt)(vector);
    }
}
