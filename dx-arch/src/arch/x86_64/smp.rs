//! Starting secondary CPUs.

use core::arch::{asm, global_asm};
use dx_base::mem::addr::{PhysAddr, PhysRange};
pub use crate::arch::smp_types::{CpuStart, SmpUnsupported};
use super::{exceptions, gdt};
use crate::arch::mmu;

macro_rules! control_register {
    ($name:literal) => {{
        let value: u64;
        // SAFETY: reading a control register
        unsafe { asm!(concat!("mov {}, ", $name), out(reg) value, options(nomem, nostack, preserves_flags)) };
        value
    }};
}

/// Physical address of the trampoline page.
const TRAMPOLINE_BASE: u32 = 0x8000;
pub(crate) const TRAMPOLINE_PAGE: PhysRange = PhysRange::new(PhysAddr::new(TRAMPOLINE_BASE as usize), 0x1000);
const DATA_OFFSET: u32 = 0x800;

// repr C cuz assembly reads this data raw
#[repr(C)]
struct TrampolineData {
    cr0: u64,
    cr3: u64,
    cr4: u64,
    efer: u64,
    stack_top: u64,
    entry: u64,
    cpu_index: u64,
}

const DATA_CR0: u32 = TRAMPOLINE_BASE + DATA_OFFSET;
const DATA_CR3: u32 = DATA_CR0 + 8;
const DATA_CR4: u32 = DATA_CR0 + 16;
const DATA_EFER: u32 = DATA_CR0 + 24;
const DATA_STACK_TOP: u32 = DATA_CR0 + 32;
const DATA_ENTRY: u32 = DATA_CR0 + 40;
const DATA_CPU_INDEX: u32 = DATA_CR0 + 48;

/// `EFER` bits carrying over
const EFER_CARRIED: u64 = (1 << 0) | (1 << 11);

global_asm!(
    include_str!("trampoline.s"),
    base = const TRAMPOLINE_BASE,
    data_cr0 = const DATA_CR0,
    data_cr3 = const DATA_CR3,
    data_cr4 = const DATA_CR4,
    data_efer = const DATA_EFER,
    data_stack_top = const DATA_STACK_TOP,
    data_entry = const DATA_ENTRY,
    data_cpu_index = const DATA_CPU_INDEX,
);

unsafe extern "C" {
    static x86_trampoline_start: u8;
    static x86_trampoline_end: u8;
}

pub fn hw_id() -> u64 {
    // Leaf 0xB reports the full 32-bit x2APIC ID, where it exists.
    if core::arch::x86_64::__cpuid(0).eax >= 0xB {
        return u64::from(core::arch::x86_64::__cpuid(0xB).edx);
    }
    u64::from(core::arch::x86_64::__cpuid(1).ebx >> 24)
}

pub fn init_this_cpu() {
    // SAFETY: called once on a secondary CPU, in long mode with interrupts masked.
    unsafe { exceptions::init_this_cpu(gdt::CpuTables::allocate()) };
    mmu::init_this_cpu().expect("PAT setup failed on a secondary CPU");
}

pub fn prepare_cpu(cpu_index: usize, stack_top: usize, entry: extern "C" fn(usize) -> !) -> Result<CpuStart, SmpUnsupported> {
    // The trampoline loads CR3 in 32-bit mode, which only holds 32 bits.
    let cr3 = mmu::root_phys().filter(|&root| root < 1 << 32).ok_or(SmpUnsupported)?;

    // Written through the direct map, but the CPU runs it at its physical
    // address until it reaches the kernel.
    let page = mmu::map_normal(TRAMPOLINE_PAGE).map_err(|_| SmpUnsupported)?;
    mmu::map_identity(TRAMPOLINE_PAGE).map_err(|_| SmpUnsupported)?;

    let data = TrampolineData {
        cr0: control_register!("cr0"),
        cr3,
        cr4: control_register!("cr4"),
        efer: read_efer() & EFER_CARRIED,
        stack_top: stack_top as u64,
        entry: entry as usize as u64,
        cpu_index: cpu_index as u64,
    };

    // SAFETY: the page is mapped, reserved for this
    unsafe {
        let start = core::ptr::addr_of!(x86_trampoline_start);
        let length = core::ptr::addr_of!(x86_trampoline_end) as usize - start as usize;
        assert!(length < DATA_OFFSET as usize, "trampoline overlaps its data");
        core::ptr::copy_nonoverlapping(start, page.as_mut_ptr(), length);
        core::ptr::write_volatile(page.add(DATA_OFFSET as usize).as_mut_ptr::<TrampolineData>(), data);
    }

    Ok(CpuStart { entry: TRAMPOLINE_BASE as u64, context: 0 })
}

fn read_efer() -> u64 {
    const IA32_EFER: u32 = 0xC000_0080;
    let (low, high): (u32, u32);
    // SAFETY: EFER exists on every long-mode CPU.
    unsafe { asm!("rdmsr", in("ecx") IA32_EFER, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    (u64::from(high) << 32) | u64::from(low)
}
/// Call once every CPU is up: the trampoline's identity mapping goes.
pub fn finish_bringup() {
    // Fails only if no CPU was ever started, when there is nothing to remove.
    let _ = mmu::unmap_identity(TRAMPOLINE_PAGE);
}
