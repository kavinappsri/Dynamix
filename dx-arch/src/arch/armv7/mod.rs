//! The 32-bit Arm (ARMv7-A) backend.

pub mod cpu;
pub mod exceptions;
pub mod fault;
pub mod gic;
pub mod mmu;
mod paging;
pub mod smccc;
pub mod timer;
pub mod context;
pub mod smp;

core::arch::global_asm!(include_str!("boot.s"));
