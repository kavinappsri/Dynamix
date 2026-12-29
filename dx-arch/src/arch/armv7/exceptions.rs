//! ARMv7-A exception vector initialization and diagnostic reporting.

use alloc::alloc::{alloc_zeroed, handle_alloc_error};
use core::alloc::Layout;
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::fmt;

use crate::arch::trap::{self, FaultClass, FaultReport};
use dx_base::util::fmt::Hex;

global_asm!(include_str!("vectors.s"), options(raw));

unsafe extern "C" {
    static vector_table: u8;
    /// Gives the calling CPU's abort, undefined and FIQ modes their own stacks.
    fn armv7_init_fault_stacks(stacks: *mut FaultStacks);
}

/// One CPU's stacks for the abort, undefined-instruction and FIQ modes
#[repr(C, align(8))]
pub struct FaultStacks {
    abort: [u8; 4096],
    undefined: [u8; 4096],
    fiq: [u8; 1024],
}

const _: () = assert!(size_of::<FaultStacks>() == 9216, "must match vectors.s");

impl FaultStacks {
    /// Allocates a set of `FaultStacks` for a secondary CPU.
    pub fn allocate() -> &'static mut Self {
        let layout = Layout::new::<Self>();
        // SAFETY: the layout has a non-zero size.
        let stacks = unsafe { alloc_zeroed(layout) }.cast::<Self>();
        if stacks.is_null() {
            handle_alloc_error(layout);
        }
        // SAFETY: freshly allocated and never freed, and all-zero bytes are a
        // valid value for every field.
        unsafe { &mut *stacks }
    }
}

/// The boot CPU's fault stacks.
struct BootFaultStacks(UnsafeCell<FaultStacks>);

// SAFETY: only `init` touches it, once, on the boot CPU.
unsafe impl Sync for BootFaultStacks {}

static BOOT_FAULT_STACKS: BootFaultStacks =
    BootFaultStacks(UnsafeCell::new(FaultStacks { abort: [0; 4096], undefined: [0; 4096], fiq: [0; 1024] }));

#[repr(C)]
#[derive(Debug)]
/// Register state captured by the assembly exception vector.
/// Layout matches the 80-byte frame in `vectors.s`.
pub struct ExceptionContext {
    /// General-purpose registers `r0` through `r12`.
    pub gpr: [u32; 13],
    /// Stack pointer of the interrupted mode.
    pub sp: u32,
    /// Link register of the interrupted mode.
    pub lr: u32,
    /// Address of the instruction that faulted.
    pub pc: u32,
    /// Saved Program Status Register (`spsr`).
    pub spsr: u32,
    /// Fault address: DFAR for a data abort, IFAR for a prefetch abort.
    pub far: u32,
    /// Fault status: DFSR for a data abort, IFSR for a prefetch abort.
    pub fsr: u32,
    _pad: u32,
}

const _: () = assert!(core::mem::size_of::<ExceptionContext>() == 80, "must match the frame in vectors.s");

/// Installs the boot CPU's fault stacks and the exception vector table.
pub fn init() {
    // SAFETY: called once, so this is the only reference to the stacks.
    unsafe { install(BOOT_FAULT_STACKS.0.get()) };
}

/// Installs a secondary CPU's own fault stacks and the exception vector table.
///
/// # Safety
/// Call once on each secondary CPU, in SVC mode with interrupts masked.
pub unsafe fn init_this_cpu(stacks: &'static mut FaultStacks) {
    // SAFETY: forwarded from the caller; the stacks live forever.
    unsafe { install(stacks) };
}

/// # Safety
/// `stacks` must stay valid and unused by anything else, and the CPU must be
/// in SVC mode with interrupts masked.
unsafe fn install(stacks: *mut FaultStacks) {
    // SAFETY: forwarded from the caller.
    unsafe {
        armv7_init_fault_stacks(stacks);
        let vector_addr = &vector_table as *const _ as u32;
        core::arch::asm!(
        "mcr p15, 0, {}, c12, c0, 0",
        in(reg) vector_addr,
        options(nostack)
        );
    }
}

/// Called by the IRQ vector after saving the interrupted context.
#[unsafe(no_mangle)]
extern "C" fn armv7_irq_entry() {
    trap::interrupt(None);
}

const VECTOR_NAMES: [&str; 8] = [
    "Reset",
    "Undefined Instruction",
    "Software Interrupt (SVC)",
    "Prefetch Abort",
    "Data Abort",
    "Reserved",
    "IRQ Interrupt",
    "FIQ Interrupt",
];

const VECTOR_UNDEFINED: usize = 1;
const VECTOR_PREFETCH_ABORT: usize = 3;
const VECTOR_DATA_ABORT: usize = 4;

/// Decoded cause of an abort, from the short-descriptor fault status.
struct Cause<'a> {
    ctx: &'a ExceptionContext,
    vector: usize,
}

impl fmt::Display for Cause<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fsr = self.ctx.fsr;
        match self.vector {
            VECTOR_DATA_ABORT => write!(
                f,
                "{} on {}  [FSR {:#x}]",
                fault_status_name(fsr),
                if fsr & (1 << 11) != 0 { "write" } else { "read" },
                fsr,
            ),
            VECTOR_PREFETCH_ABORT => write!(f, "{}  [FSR {:#x}]", fault_status_name(fsr), fsr),
            VECTOR_UNDEFINED => write!(f, "undefined instruction"),
            _ => write!(f, "taken through the {} vector", VECTOR_NAMES.get(self.vector).unwrap_or(&"unknown")),
        }
    }
}

/// FS[4:0] = FSR[10] : FSR[3:0].
fn fault_status_name(fsr: u32) -> &'static str {
    match (fsr & 0xF) | (((fsr >> 10) & 1) << 4) {
        0b00001 => "alignment fault",
        0b00010 => "debug event",
        0b00011 => "access flag fault (section)",
        0b00100 => "instruction cache maintenance fault",
        0b00101 => "translation fault (section)",
        0b00110 => "access flag fault (page)",
        0b00111 => "translation fault (page)",
        0b01000 => "synchronous external abort",
        0b01001 => "domain fault (section)",
        0b01011 => "domain fault (page)",
        0b01100 => "external abort on translation table walk (level 1)",
        0b01101 => "permission fault (section)",
        0b01110 => "external abort on translation table walk (level 2)",
        0b01111 => "permission fault (page)",
        0b10110 => "asynchronous external abort",
        _ => "unknown fault status",
    }
}

/// Register dump, with three values per row.
struct Registers<'a>(&'a ExceptionContext);

impl fmt::Display for Registers<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = self.0;
        for (row, chunk) in c.gpr.chunks(3).enumerate() {
            for (i, value) in chunk.iter().enumerate() {
                write!(f, "r{:<2} {}  ", row * 3 + i, Hex(*value as usize))?;
            }
            writeln!(f)?;
        }
        writeln!(f, "sp  {}  lr  {}", Hex(c.sp as usize), Hex(c.lr as usize))?;
        writeln!(f, "spsr {}  fsr {}  far {}", Hex(c.spsr as usize), Hex(c.fsr as usize), Hex(c.far as usize))
    }
}

#[unsafe(no_mangle)]
/// Reports an exception from the assembly vector table.
pub extern "C" fn rust_exception_handler(ctx: &ExceptionContext, vector_id: usize) -> ! {
    let far_valid = matches!(vector_id, VECTOR_PREFETCH_ABORT | VECTOR_DATA_ABORT);

    let cause = Cause { ctx, vector: vector_id };
    let registers = Registers(ctx);
    let report = FaultReport {
        class: FaultClass::Exception,
        kind: VECTOR_NAMES.get(vector_id).copied().unwrap_or("Unknown exception"),
        cause: &cause,
        pc: Some(ctx.pc as usize),
        fault_addr: far_valid.then_some(ctx.far as usize),
        registers: Some(&registers),
        // r11 is the frame pointer in ARM state.
        frame_pointer: ctx.gpr[11] as usize,
        link_register: Some(ctx.lr as usize),
        stack_hint: ctx.sp as usize,
        code: vector_id as u8,
    };
    trap::fatal(&report)
}
