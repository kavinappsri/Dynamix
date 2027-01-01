//! Fault and panic reporting, on every output the kernel has.
//!
//! Nothing here waits for a lock: the faulting code may be holding it.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use dx_arch::arch::trap::{FaultClass, FaultReport, TrapHandlers};
use dx_arch::arch::{self, cpu};
use dx_base::util::fmt::Hex;
use dx_kcore::runtime::{console, interrupts, ipi, klog, sched};

use crate::output;
use crate::text_display::FaultScreen;

/// Most log lines a fatal report ends with.
const LOG_LINES: u64 = 24;

/// Maximum frames to print, including the faulting `pc`.
const MAX_FRAMES: usize = 24;

/// Maximum frame-pointer distance from the faulting stack hint.
const MAX_STACK_SPAN: usize = 256 * 1024;

/// Maximum distance from `dynamix_fault_anchor` for a return address.
const IMAGE_WINDOW: usize = 32 * 1024 * 1024;

/// What the architecture backends call for traps.
static TRAPS: TrapHandlers = TrapHandlers {
    fatal,
    report: print,
    interrupt: interrupts::handle_interrupt,
};

/// Connects the CPU's trap entry to the kernel and installs the exception vectors.
pub fn init() {
    arch::trap::set_handlers(&TRAPS);
    arch::exceptions::init();
}

/// The serial console, or the architecture's last resort before a driver has bound one.
struct Serial;

impl Write for Serial {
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
        let _ = Serial.write_str("\n!!! Fault while reporting a fault, halting !!!\n");
        cpu::hlt_frvr();
    }

    // Silence the other CPUs so their output does not interleave with the report.
    ipi::stop_others();

    // Clear the screen first: its colour still shows if serial output hangs.
    let framebuffer = output::framebuffer();
    let color = class_color(report.class);
    let screen = framebuffer.and_then(|framebuffer| FaultScreen::new(framebuffer, color));
    if let (None, Some(framebuffer)) = (&screen, framebuffer) {
        // Too small for text.
        framebuffer.fill(color);
    }

    // Serial goes first, so a fault while drawing cannot lose the report.
    let _ = write_report(&mut Serial, report);
    write_log_tail(&mut Serial, LOG_LINES);
    if let Some(mut screen) = screen {
        let _ = write_report(&mut screen, report);
        // As many of the newest lines as leave room for the lines around them.
        let room = screen.rows_left().saturating_sub(4);
        let mut lines = LOG_LINES;
        while lines > 0 && screen.measure(|out| klog::dump_tail_nowait(out, lines)) > room {
            lines -= 1;
        }
        write_log_tail(&mut screen, lines);
    }
    cpu::hlt_frvr()
}

/// The end of a fatal report: the newest log lines.
fn write_log_tail(out: &mut dyn Write, lines: u64) {
    let _ = writeln!(out, "\nLast kernel log lines:");
    klog::dump_tail_nowait(out, lines);
    let _ = writeln!(out, "\nSystem halted.");
}

/// Prints a fault report without halting. The screen is skipped if it is busy.
pub fn print(report: &FaultReport<'_>) {
    let _ = write_report(&mut Serial, report);
    if let Some(mut screen) = output::screen_if_free() {
        let _ = write_report(&mut screen, report);
    }
}

fn write_report(out: &mut dyn Write, report: &FaultReport<'_>) -> fmt::Result {
    writeln!(out, "\n=== DYNAMIX STAGE FRIGHT: {} ===", report.kind)?;
    writeln!(out, "cause : {}", report.cause)?;
    write!(out, "task  : ")?;
    sched::describe_current(out)?;
    writeln!(out)?;
    if report.class == FaultClass::Exception {
        writeln!(out, "code  : {:#04x}", report.code)?;
    }
    if let Some(pc) = report.pc {
        writeln!(out, "pc    : {}", Hex(pc))?;
    }
    if let Some(addr) = report.fault_addr {
        writeln!(out, "addr  : {}", Hex(addr))?;
        if arch::mmu::is_stack_guard(addr) {
            writeln!(out, "note  : kernel stack overflow (the address is a guard page)")?;
        }
    }
    if let Some(registers) = report.registers {
        writeln!(out, "registers:")?;
        write!(out, "{registers}")?;
    }
    print_backtrace(out, report);
    writeln!(out, "anchor: {}", Hex(dynamix_fault_anchor as *const () as usize))
}

fn in_image(address: usize) -> bool {
    address.abs_diff(dynamix_fault_anchor as *const () as usize) < IMAGE_WINDOW
}

fn print_backtrace(out: &mut dyn Write, report: &FaultReport<'_>) {
    let _ = writeln!(out, "backtrace (code addresses, symbolize with cargo xtask symbolize):");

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

/// The screen's background colour for a fault class.
const fn class_color(class: FaultClass) -> u32 {
    match class {
        FaultClass::Exception => 0x00_50_00_50, // magenta
        FaultClass::Panic => 0x00_60_00_00,     // red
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
