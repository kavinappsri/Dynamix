//! Fatal fault reporting.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use dx_arch::arch::trap::TrapHandlers;
use dx_arch::arch::{self, cpu};
use crate::runtime::console;
use dx_base::framebuffer::FirmwareFramebuffer;
use dx_arch::sync::StaticCell;

/// Maximum frames to print, including the faulting `pc`.
const MAX_FRAMES: usize = 24;

/// Maximum frame-pointer distance from the faulting stack hint.
const MAX_STACK_SPAN: usize = 256 * 1024;

/// Maximum distance from `dynamix_fault_anchor` for a return address.
const IMAGE_WINDOW: usize = 32 * 1024 * 1024;

static FAULT_FRAMEBUFFER: StaticCell<FirmwareFramebuffer> = StaticCell::uninit();

pub use dx_arch::arch::trap::{FaultClass, FaultReport};
pub use dx_base::util::fmt::Hex;

/// What the architecture backends call for traps.
static TRAPS: TrapHandlers = TrapHandlers {
    fatal,
    report: print,
    interrupt: crate::runtime::interrupts::handle_interrupt,
};

/// Connects the CPU's trap entry to the kernel and installs the exception vectors.
pub fn init() {
    arch::trap::set_handlers(&TRAPS);
    arch::exceptions::init();
}

/// Registers the framebuffer for fatal reports. The first call takes effect.
pub fn set_framebuffer(framebuffer: FirmwareFramebuffer) {
    FAULT_FRAMEBUFFER.get_or_init(|| framebuffer);
}

/// The framebuffer registered with [`set_framebuffer`], if any.
pub fn framebuffer() -> Option<&'static FirmwareFramebuffer> {
    FAULT_FRAMEBUFFER.get()
}

struct Out;

impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        match console::get() {
            Some(uart) => uart.write_str(s),
            None => s.bytes().for_each(arch::fault::emergency_putc),
        }
        Ok(())
    }
}

/// Address printed in reports to calculate the image load slide.
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn dynamix_fault_anchor() {}

static FATAL: AtomicBool = AtomicBool::new(false);

/// Reports a fault that cannot be recovered from and halts the machine.
pub fn fatal(report: &FaultReport<'_>) -> ! {
    cpu::irq_disable();

    if FATAL.swap(true, Ordering::AcqRel) {
        let _ = Out.write_str("\n!!! Fault while reporting a fault, halting !!!\n");
        cpu::hlt_frvr();
    }

    // Silence the other CPUs so their output does not interleave with the report.
    crate::runtime::ipi::stop_others();

    // Paint first in case serial output hangs.
    paint(report.class, report.code);

    print(report);
    // Include recent logs in the report.
    let _ = writeln!(Out, "\nLast kernel log lines:");
    crate::runtime::klog::dump_tail_nowait(&mut Out, 24);
    let _ = writeln!(Out, "\nSystem halted.");
    cpu::hlt_frvr()
}

/// Prints a fault report without halting.
pub fn print(report: &FaultReport<'_>) {
    let mut out = Out;
    let _ = writeln!(out, "\n=== DYNAMIX FAULT: {} ===", report.kind);
    let _ = writeln!(out, "cause : {}", report.cause);
    let _ = write!(out, "task  : ");
    let _ = crate::runtime::sched::describe_current(&mut out);
    let _ = writeln!(out);
    if let Some(pc) = report.pc {
        let _ = writeln!(out, "pc    : {}", Hex(pc));
    }
    if let Some(addr) = report.fault_addr {
        let _ = writeln!(out, "addr  : {}", Hex(addr));
        if dx_arch::arch::mmu::is_stack_guard(addr) {
            let _ = writeln!(out, "note  : kernel stack overflow (the address is a guard page)");
        }
    }
    if let Some(registers) = report.registers {
        let _ = writeln!(out, "registers:");
        let _ = write!(out, "{registers}");
    }
    print_backtrace(&mut out, report);
    let _ = writeln!(out, "anchor: {}", Hex(dynamix_fault_anchor as *const () as usize));
}

fn in_image(address: usize) -> bool {
    address.abs_diff(dynamix_fault_anchor as *const () as usize) < IMAGE_WINDOW
}

fn print_backtrace(out: &mut Out, report: &FaultReport<'_>) {
    let _ = writeln!(out, "backtrace (code addresses, symbolize with scripts/symbolize.py):");

    let mut n = 0;
    if let Some(pc) = report.pc {
        let _ = writeln!(out, "  #{n} {} pc", Hex(pc));
        n += 1;
    }
    if let Some(lr) = report.link_register {
        let _ = writeln!(out, "  #{n} {} lr", Hex(lr));
        n += 1;
    }

    walk_frame_chain(out, report, n);
}

fn walk_frame_chain(out: &mut dyn Write, report: &FaultReport<'_>, mut n: usize) {
    let word = size_of::<usize>();
    let mut fp = report.frame_pointer;
    let mut first = true;
    while n < MAX_FRAMES {
        let plausible = fp != 0
            && fp.is_multiple_of(word)
            && fp.saturating_add(0x1000) >= report.stack_hint
            && fp.saturating_sub(report.stack_hint) <= MAX_STACK_SPAN;
        if !plausible {
            break;
        }

        // SAFETY: `fp` is aligned and within the stack span; `FATAL` catches a
        // nested fault if the address is not mapped.
        let (next, ret) = unsafe { ((fp as *const usize).read(), ((fp + word) as *const usize).read()) };
        if ret == 0 || !in_image(ret) {
            break;
        }
        // Skip the link register already printed above.
        let duplicate = first && Some(ret) == report.link_register;
        first = false;
        if !duplicate {
            let _ = writeln!(out, "  #{n} {}", Hex(ret));
            n += 1;
        }
        if next <= fp {
            break;
        }
        fp = next;
    }
}

/// The fallback framebuffer colour for a fault class.
const fn class_color(class: FaultClass) -> u32 {
    match class {
        FaultClass::Exception => 0x00_FF_00_FF, // magenta
        FaultClass::Panic => 0x00_FF_00_00,     // red
    }
}

fn paint(class: FaultClass, code: u8) {
    const WHITE: u32 = 0x00_FF_FF_FF;
    const BLACK: u32 = 0x00_00_00_00;
    const CELL: usize = 24;

    let Some(fb) = framebuffer() else { return };

    fb.fill(class_color(class));
    for bit in 0..8usize {
        let color = if (code >> (7 - bit)) & 1 != 0 { WHITE } else { BLACK };
        fb.fill_rect(8 + bit * (CELL + 4), 8, CELL, CELL, color);
    }
}

/// Reports a kernel panic and halts. Call from `#[panic_handler]`.
#[inline(never)]
pub fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    let marker = 0u8;
    let report = FaultReport {
        class: FaultClass::Panic,
        kind: "Kernel panic",
        cause: info,
        pc: None,
        fault_addr: None,
        registers: None,
        frame_pointer: arch::fault::current_frame_pointer(),
        link_register: None,
        stack_hint: core::hint::black_box(&marker) as *const u8 as usize,
        code: 0,
    };
    fatal(&report)
}

/// Crash cases for testing the fault path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashKind {
    Panic,
    UnmappedRead,
    UndefinedInstruction,
}

/// Triggers a crash.
pub fn crash(kind: CrashKind) -> ! {
    match kind {
        CrashKind::Panic => panic!("deliberate crash test"),
        CrashKind::UnmappedRead => {
            // The top page is unmapped.
            let address = (usize::MAX & !0xFFF) as *const u32;
            // SAFETY: not safe on purpose
            let value = unsafe { core::ptr::read_volatile(address) };
            panic!("unmapped read unexpectedly returned {value:#x}")
        }
        CrashKind::UndefinedInstruction => {
            arch::fault::undefined_instruction();
            panic!("undefined instruction did not fault")
        }
    }
}
