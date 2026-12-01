//! The CPU dependent half of fault reporting; the report itself is
//! [`crate::runtime::fault`].

use core::arch::asm;
use core::fmt::Write;

use super::handoff;
use super::port::{inb, outb};
use crate::runtime::fault::{FaultReport, Hex};

/// Most candidates the stack scan prints.
const MAX_SCAN_HITS: usize = 48;

/// How much stack the scan looks at.
const MAX_SCAN_BYTES: usize = 8 * 1024;

/// Output with no driver and no setup. x86_64 has a fixed place to look:
/// COM1 in port I/O space.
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
    // SAFETY: not safe, on purpose: this is the fault being tested.
    unsafe { asm!("ud2") };
}

/// Prints the backtrace lines after the first `n`.
///
/// The UEFI target uses the Windows x64 ABI, where `rbp` does not reliably
/// point at a `[previous rbp, return address]` record, so the frame chain
/// cannot be followed here. Scan the stack instead: print every value on it
/// that looks like a return address (inside the kernel image, and directly
/// after a `call` instruction). This is a heuristic: it finds the real return
/// addresses, plus stale ones left over from earlier calls that happen to
/// still be on the stack.
pub fn backtrace(out: &mut dyn Write, report: &FaultReport<'_>, mut n: usize) {
    let Some((image_start, image_end)) = handoff::image_bounds() else {
        let _ = writeln!(out, "  (image bounds not known yet, no stack scan)");
        return;
    };
    let _ = writeln!(out, "  (stack scan: candidates only, nearest call first; may include stale entries)");

    let word = size_of::<usize>();
    let start = report.stack_hint & !(word - 1);
    let top = handoff::stack::stack_top();
    let end = if top >= start && top - start <= MAX_SCAN_BYTES { top } else { start + 2048 };

    let mut hits = 0;
    let mut at = start;
    while at < end && hits < MAX_SCAN_HITS {
        // SAFETY: within the boot stack (or a couple of KiB above the stack
        // pointer when that is not the boot stack); a bad read is caught by
        // the fault reporter's re-entry guard.
        let value = unsafe { (at as *const usize).read() };
        if follows_call(value, image_start, image_end) {
            let _ = writeln!(out, "  #{n} {} ?", Hex(value));
            n += 1;
            hits += 1;
        }
        at += word;
    }
}

/// Whether `address` lies inside the image and the bytes just before it are
/// the end of a `call` instruction, so it could be a return address.
fn follows_call(address: usize, image_start: usize, image_end: usize) -> bool {
    // The last 8 bytes before a return address are examined, so all of them
    // must be inside the image.
    if address < image_start + 8 || address >= image_end {
        return false;
    }
    // SAFETY: `address - 8 .. address` is inside the mapped kernel image.
    let b = |back: usize| unsafe { ((address - back) as *const u8).read() };

    b(5) == 0xE8                                      // call rel32
        || (b(6) == 0xFF && b(5) == 0x15)             // call [rip + disp32]
        || (b(6) == 0xFF && (b(5) & 0xF8) == 0x90)    // call [reg + disp32]
        || (b(3) == 0xFF && (b(2) & 0xF8) == 0x50)    // call [reg + disp8]
        || (b(2) == 0xFF && (b(1) & 0xF8) == 0xD0)    // call reg
        || (b(3) == 0x41 && b(2) == 0xFF && (b(1) & 0xF8) == 0xD0) // call r8-r15
}
