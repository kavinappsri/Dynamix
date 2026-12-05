//! Fatal fault reporting.
//!
//! What to print and where is decided here; what depends on the CPU (the
//! backtrace strategy, raw output before any driver, reading the frame
//! pointer) is in [`crate::arch::fault`].

use core::fmt::{self, Display, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{self, cpu};
use crate::device::class::serial;
use crate::firmware::framebuffer::FirmwareFramebuffer;
use crate::util::sync::StaticCell;

/// Frames printed at most, including the faulting `pc`.
#[allow(dead_code)] // only the frame-chain walk (Arm) uses it
const MAX_FRAMES: usize = 24;

/// How far above the faulting stack pointer a frame record may be before the
/// walk gives up
#[allow(dead_code)] // only the frame-chain walk (Arm) uses it
const MAX_STACK_SPAN: usize = 256 * 1024;

/// A code address is only believed if it lies this close to the kernel image
/// (measured from `dynamix_fault_anchor`). The image is a few MiB; anything
/// further away is a stale or garbage stack value, not a return address.
#[allow(dead_code)] // only the frame-chain walk (Arm) uses it
const IMAGE_WINDOW: usize = 32 * 1024 * 1024;

static FAULT_FRAMEBUFFER: StaticCell<FirmwareFramebuffer> = StaticCell::uninit();

/// Installs the CPU's exception handlers (the vector table, or the IDT), so
/// that exceptions end up in [`fatal`].
pub fn init() {
    arch::exceptions::init();
}

/// Registers a (mapped) framebuffer to paint when something fatal happens: an
/// exception, or a kernel panic. Only the first call counts.
pub fn set_framebuffer(framebuffer: FirmwareFramebuffer) {
    FAULT_FRAMEBUFFER.get_or_init(|| framebuffer);
}

/// The framebuffer registered with [`set_framebuffer`], if any.
pub fn framebuffer() -> Option<&'static FirmwareFramebuffer> {
    FAULT_FRAMEBUFFER.get()
}

/// A pointer-sized value printed as `0x` plus zero-padded hex digits, so the
/// report lines up on every architecture.
pub struct Hex(pub usize);

impl Display for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#0w$x}", self.0, w = 2 + 2 * size_of::<usize>())
    }
}

/// What kind of death this is; decides the fallback framebuffer color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultClass {
    /// A CPU exception (data abort, page fault, undefined instruction, ...).
    Exception,
    /// A Rust panic.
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

/// Everything the reporter needs to know about a fault. Each architecture
/// fills this from its saved exception context.
pub struct FaultReport<'a> {
    pub class: FaultClass,
    /// Short name of the fault, e.g. `#PF page fault` or `Data Abort`.
    pub kind: &'a str,
    /// Human readable cause, decoded from the architecture's syndrome registers.
    pub cause: &'a dyn Display,
    /// The instruction that faulted, if there is one.
    pub pc: Option<usize>,
    /// The memory address involved, where the architecture reports one.
    pub fault_addr: Option<usize>,
    /// A register dump; each line must end in a newline.
    pub registers: Option<&'a dyn Display>,
    /// Frame pointer of the faulting code, the start of the backtrace chain.
    /// Zero if unknown.
    pub frame_pointer: usize,
    /// Link register, for architectures where it is the caller of a leaf function.
    pub link_register: Option<usize>,
    /// Any address on (or next to) the faulting stack, usually its stack
    /// pointer. Used to sanity check frame pointers before dereferencing them.
    pub stack_hint: usize,
    /// One byte identifying the fault (vector, exception class, ...). Shown as
    /// eight black/white squares on the framebuffer.
    pub code: u8,
}

/// Where fault output goes: the active serial device, or, before one was
/// probed, whatever raw output the architecture can do blindly
/// ([`arch::fault::emergency_putc`]).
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

/// Marker symbol: its run-time address is printed with every report so a
/// symbolizer can compute the image's load slide.
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn dynamix_fault_anchor() {}

static FATAL: AtomicBool = AtomicBool::new(false);

/// Reports a fault that cannot be recovered from and halts the machine.
///
/// A fault that happens while this runs does not recurse: the second entry
/// prints one line through the raw output path and halts.
pub fn fatal(report: &FaultReport<'_>) -> ! {
    cpu::irq_disable();

    if FATAL.swap(true, Ordering::AcqRel) {
        let _ = Out.write_str("\n!!! Fault while reporting a fault, halting !!!\n");
        cpu::hlt_frvr();
    }

    // Paint first: it works without serial, and it still shows up if the
    // serial output below hangs.
    paint(report.class, report.code);

    print(report);
    // The last things the kernel said are often the best clue. `Out` is the
    // serial port (or COM1 before there is one), so this works early too.
    let _ = writeln!(Out, "\nLast kernel log lines:");
    crate::runtime::klog::dump_tail_nowait(&mut Out, 24);
    let _ = writeln!(Out, "\nSystem halted.");
    cpu::hlt_frvr()
}

/// Prints the report without halting (for faults the kernel survives, such as
/// an x86 breakpoint).
pub fn print(report: &FaultReport<'_>) {
    let mut out = Out;
    let _ = writeln!(out, "\n=== DYNAMIX FAULT: {} ===", report.kind);
    let _ = writeln!(out, "cause : {}", report.cause);
    // The task the fault happened in; prints nothing before the scheduler is up.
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

#[allow(dead_code)] // only the frame-chain walk (Arm) uses it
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

/// Follows the frame-pointer chain, printing a line per return address after
/// the first `n` lines. Frame records are `[previous frame pointer, return
/// address]` on aarch64 and on Arm (in Arm state, with `r11`) when the code is
/// built with frame pointers. For the backends whose CPUs can walk it.
#[allow(dead_code)] // only the Arm backends use it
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

        // SAFETY: `fp` is aligned and within `MAX_STACK_SPAN` of the faulting
        // stack, so it is overwhelmingly likely to be mapped stack memory. If
        // it is not, the nested fault is caught by the `FATAL` guard.
        let (next, ret) = unsafe { ((fp as *const usize).read(), ((fp + word) as *const usize).read()) };
        if ret == 0 || !in_image(ret) {
            break;
        }
        // In a function that has set up its frame, the first return address
        // is the link register that was just printed.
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

/// The color fallback for machines with no serial: the whole framebuffer in
/// the class color, and eight squares (most significant bit first) showing
/// `code`, white for 1 and black for 0.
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

/// The kernel's panic handler body: reports through the same path as a CPU
/// exception, then halts. Call it from `#[panic_handler]`.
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

/// Ways to kill the kernel on purpose, to check that the fault path works on
/// the architecture at hand. Each one is the same request on every
/// architecture; how it is carried out is the HAL's business.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashKind {
    /// A Rust `panic!`.
    Panic,
    /// A read from an address that is not mapped.
    UnmappedRead,
    /// Execution of a permanently undefined instruction.
    UndefinedInstruction,
}

/// Triggers the requested crash. Never returns.
pub fn crash(kind: CrashKind) -> ! {
    match kind {
        CrashKind::Panic => panic!("deliberate crash test"),
        CrashKind::UnmappedRead => {
            // The very top page of the address space: not mapped by any of
            // the kernel's page tables.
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
