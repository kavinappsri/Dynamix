//! The 32-bit Arm (ARMv7-A) backend.

pub mod cpu;
pub mod exceptions;
pub mod fault;
pub mod mmu;
pub mod smccc;
pub mod timer;
pub mod context;

core::arch::global_asm!(include_str!("boot.s"));
