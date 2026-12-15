//! AArch64 fault-reporting support.

use core::arch::asm;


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
