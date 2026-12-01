//! The CPU dependent half of fault reporting; the report itself is
//! [`crate::runtime::fault`].

use core::arch::asm;
use core::fmt::Write;

use crate::runtime::fault::{self, FaultReport};

/// Output with no driver and no setup
pub fn emergency_putc(_byte: u8) {}

/// The frame pointer register of the running code.
#[inline(always)]
pub fn current_frame_pointer() -> usize {
    let fp: usize;
    // SAFETY: reads a register, nothing else.
    unsafe { asm!("mov {}, r11", out(reg) fp, options(nomem, nostack, preserves_flags)) };
    fp
}

/// Executes a permanently undefined instruction.
pub fn undefined_instruction() {
    // SAFETY: not safe, on purpose: this is the fault being tested.
    unsafe { asm!(".inst 0xe7f000f0") };
}

/// Prints the backtrace lines after the first `n`. Frame records are
/// `[previous frame pointer, return address]` when the code is built with
/// frame pointers, so the chain can be followed.
pub fn backtrace(out: &mut dyn Write, report: &FaultReport<'_>, n: usize) {
    fault::walk_frame_chain(out, report, n);
}
