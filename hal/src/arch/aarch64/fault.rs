//! AArch64 fault-reporting support.

use core::arch::asm;
use core::fmt::Write;

use crate::runtime::fault::{self, FaultReport};

/// No emergency output is available on this architecture.
pub fn emergency_putc(_byte: u8) {}

/// The frame pointer register of the running code.
#[inline(always)]
pub fn current_frame_pointer() -> usize {
    let fp: usize;
    // SAFETY: only reads a register.
    unsafe { asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags)) };
    fp
}

/// Executes a permanently undefined instruction.
pub fn undefined_instruction() {
    // SAFETY: not safe, on purpose: this is the fault being tested.
    unsafe { asm!(".inst 0x00000000") };
}

/// Prints backtrace lines after the first `n` using the frame-pointer chain.
pub fn backtrace(out: &mut dyn Write, report: &FaultReport<'_>, n: usize) {
    fault::walk_frame_chain(out, report, n);
}
