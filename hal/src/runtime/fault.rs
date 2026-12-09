//! Fatal fault reporting.

use core::fmt::{self, Display, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{self, cpu};
use crate::device::class::serial;
use crate::firmware::framebuffer::FirmwareFramebuffer;
use crate::util::sync::StaticCell;

/// Maximum frames to print, including the faulting `pc`.
#[allow(dead_code)]
const MAX_FRAMES: usize = 24;

/// Maximum frame-pointer distance from the faulting stack hint.
#[allow(dead_code)]
const MAX_STACK_SPAN: usize = 256 * 1024;

/// Maximum distance from `dynamix_fault_anchor` for a return address.
#[allow(dead_code)]
const IMAGE_WINDOW: usize = 32 * 1024 * 1024;

static FAULT_FRAMEBUFFER: StaticCell<FirmwareFramebuffer> = StaticCell::uninit();

/// Installs CPU exception handlers.
pub fn init() {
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

/// Formats a pointer-sized value as zero-padded hexadecimal.
pub struct Hex(pub usize);

impl Display for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#0w$x}", self.0, w = 2 + 2 * size_of::<usize>())
    }
}

/// Fault type and fallback framebuffer color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultClass {
    Exception,
    Panic,
}

impl FaultClass {
    const fn color(self) -> u32 {
        match self {
            FaultClass::Exception => 0x00_FF_00_FF, // magenta
            FaultClass::Panic => 0x00_FF_00_00,     // red
        }
    }
}

/// Fault details from the architecture's saved exception context.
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

struct Out;

impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        match serial::primary() {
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
    }
    if let Some(registers) = report.registers {
        let _ = writeln!(out, "registers:");
        let _ = write!(out, "{registers}");
    }
    print_backtrace(&mut out, report);
    let _ = writeln!(out, "anchor: {}", Hex(dynamix_fault_anchor as *const () as usize));
}

#[allow(dead_code)]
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

    arch::fault::backtrace(out, report, n);
}

#[allow(dead_code)]
pub(crate) fn walk_frame_chain(out: &mut dyn Write, report: &FaultReport<'_>, mut n: usize) {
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

fn paint(class: FaultClass, code: u8) {
    const WHITE: u32 = 0x00_FF_FF_FF;
    const BLACK: u32 = 0x00_00_00_00;
    const CELL: usize = 24;

    let Some(fb) = framebuffer() else { return };

    fb.fill(class.color());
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
            // SAFETY: not safe, on purpose: this is the fault being tested.
            let value = unsafe { core::ptr::read_volatile(address) };
            panic!("unmapped read unexpectedly returned {value:#x}")
        }
        CrashKind::UndefinedInstruction => {
            arch::fault::undefined_instruction();
            panic!("undefined instruction did not fault")
        }
    }
}
