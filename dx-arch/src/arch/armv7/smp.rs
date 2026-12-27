//! Starting secondary CPUs.

use dx_base::mem::addr::VirtAddr;
use alloc::boxed::Box;
use core::arch::asm;
use crate::arch::{exceptions, mmu};
use crate::arch::exceptions::FaultStacks;
pub use crate::arch::smp_types::{CpuStart, SmpUnsupported};

macro_rules! read_cp15 {
    ($($operands:literal),+) => {{
        let value: u32;
        // SAFETY: reading a system register has no side effects.
        unsafe { asm!(concat!("mrc p15, ", $($operands),+, "\n"), out(reg) value, options(nomem, nostack, preserves_flags)) };
        value
    }};
}

unsafe extern "C" {
    fn _secondary_entry();
}

/// Cache line size the block is cleaned by
const CACHE_LINE: usize = 32;

#[repr(C, align(64))]
struct StartBlock {
    ttbr0: u32,
    ttbr1: u32,
    ttbcr: u32,
    dacr: u32,
    sctlr: u32,
    stack_top: u32,
    entry: u32,
    cpu_index: u32,
}

pub fn hw_id() -> u64 {
    const AFFINITY_MASK: u32 = 0x00FF_FFFF;
    (read_cp15!("0, {}, c0, c0, 5") & AFFINITY_MASK) as u64
}

pub fn init_this_cpu() {
    // SAFETY: called once on a secondary CPU, in SVC mode with interrupts masked.
    unsafe { exceptions::init_this_cpu(FaultStacks::allocate()) };
    super::mmu::retire_identity_map();
}

pub fn prepare_cpu(cpu_index: usize, stack_top: usize, entry: extern "C" fn(usize) -> !,) -> Result<CpuStart, SmpUnsupported> {
    let block = StartBlock {
        // It turns its MMU on while running at a physical address.
        ttbr0: super::mmu::identity_ttbr0(),
        ttbr1: read_cp15!("0, {}, c2, c0, 1"),
        ttbcr: read_cp15!("0, {}, c2, c0, 2"),
        dacr: read_cp15!("0, {}, c3, c0, 0"),
        // The boot CPU runs with the MMU and caches on, so its SCTLR already has them enabled.
        sctlr: read_cp15!("0, {}, c1, c0, 0"),
        stack_top: stack_top as u32,
        entry: entry as usize as u32,
        cpu_index: cpu_index as u32,
    };

    let block = Box::leak(Box::new(block));
    let context = block as *const StartBlock as usize;
    clean_to_memory(context, size_of::<StartBlock>());

    let entry = mmu::virt_to_phys(VirtAddr::from_ptr(_secondary_entry as *const ()));
    let context = mmu::virt_to_phys(VirtAddr::new(context));
    Ok(CpuStart { entry: entry.as_usize() as u64, context: context.as_usize() as u64 })
}

fn clean_to_memory(start: usize, len: usize) {
    let end = start + len;
    let mut line = start & !(CACHE_LINE - 1);
    while line < end {
        // SAFETY: cleaning a line of mapped memory changes no data (DCCMVAC).
        unsafe { asm!("mcr p15, 0, {}, c7, c10, 1", in(reg) line, options(nostack, preserves_flags)) };
        line += CACHE_LINE;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb", options(nostack, preserves_flags)) };
}
pub fn finish_bringup() {}
