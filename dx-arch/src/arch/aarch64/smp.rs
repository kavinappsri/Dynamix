//! Starting secondary CPUs.

use dx_base::mem::addr::VirtAddr;
use alloc::boxed::Box;
use core::arch::asm;
use crate::arch::mmu;
pub use crate::arch::smp_types::{CpuStart, SmpUnsupported};

macro_rules! read_system_register {
    ($name:literal) => {{
        let value: u64;
        unsafe { asm!(concat!("mrs {}, ", $name), out(reg) value, options(nomem, nostack, preserves_flags)) };
        value
    }};
}

unsafe extern "C" {
    fn _secondary_entry();
}

/// Cache line size the block is aligned and cleaned by.
const CACHE_LINE: usize = 64;

#[repr(C, align(64))]
struct StartBlock {
    ttbr0: u64,
    ttbr1: u64,
    mair: u64,
    tcr: u64,
    sctlr: u64,
    stack_top: u64,
    entry: u64,
    cpu_index: u64,
}

const _: () = assert!(size_of::<StartBlock>() == CACHE_LINE);

/// Calling CPU's hardware id
pub fn hw_id() -> u64 {
    const AFFINITY_MASK: u64 = 0x0000_00FF_00FF_FFFF;
    let mpidr: u64;
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack, preserves_flags)) };
    mpidr & AFFINITY_MASK
}

pub fn init_this_cpu() {
    super::exceptions::init();
    super::mmu::retire_identity_map();
}

pub fn prepare_cpu(cpu_index: usize, stack_top: usize, entry: extern "C" fn(usize) -> !) -> Result<CpuStart, SmpUnsupported> {
    let mut block = StartBlock {
        ttbr0: read_system_register!("ttbr0_el1"),
        ttbr1: read_system_register!("ttbr1_el1"),
        mair: read_system_register!("mair_el1"),
        tcr: read_system_register!("tcr_el1"),
        sctlr: read_system_register!("sctlr_el1"),
        stack_top: stack_top as u64,
        entry: entry as usize as u64,
        cpu_index: cpu_index as u64,
    };

    // boot cpu runs with mmu on & caches on, so these r already enabled
    block.sctlr |= 0b101 | (1 << 12);
    // It turns its MMU on while running at a physical address.
    block.tcr &= !super::mmu::TCR_EPD0;

    let block: &'static StartBlock = Box::leak(Box::new(block));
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
        // SAFETY: cleaning a line of mapped memory changes no data.
        unsafe { asm!("dc cvac, {}", in(reg) line, options(nostack, preserves_flags)) };
        line += CACHE_LINE;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}
/// Call once every CPU is up. Nothing is left over from starting them here.
pub fn finish_bringup() {}
