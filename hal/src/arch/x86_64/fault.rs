//! x86_64 fault-reporting support.

use core::arch::asm;
use core::fmt::Write;

use super::port::{inb, outb};
use crate::runtime::fault::{self, FaultReport};


/// Writes to COM1 without relying on driver setup.
pub fn emergency_putc(byte: u8) {
    const COM1: u16 = 0x3F8;
    const LINE_STATUS: u16 = 5;
    const TX_EMPTY: u8 = 1 << 5;

    // SAFETY: COM1 is a plain I/O port; a machine without one just ignores it.
    unsafe {
        for _ in 0..10_000 {
            if inb(COM1 + LINE_STATUS) & TX_EMPTY != 0 {
                break;
            }
        }
        outb(COM1, byte);
    }
}

/// The frame pointer register of the running code.
#[inline(always)]
pub fn current_frame_pointer() -> usize {
    let fp: usize;
    // SAFETY: reads a register, nothing else.
    unsafe { asm!("mov {}, rbp", out(reg) fp, options(nomem, nostack, preserves_flags)) };
    fp
}

/// Executes a permanently undefined instruction.
pub fn undefined_instruction() {
    // SAFETY: not safe on purpose
    unsafe { asm!("ud2") };
}

pub fn backtrace(out: &mut dyn Write, report: &FaultReport<'_>, n: usize) {
    fault::walk_frame_chain(out, report, n);
}
