//! The architecture backends
//!
//! | module        | what                                                          |
//! |---------------|---------------------------------------------------------------|
//! | [`cpu`]       | interrupt masking, idling, halting, the per-CPU base register |
//! | [`context`]   | kernel-stack switching for the scheduler                      |
//! | [`mmu`]       | page tables; wrapped by [`crate::mem::mmu`]                   |
//! | [`timer`]     | the free-running clock and busy-waits                         |
//! | [`exceptions`]| installs the exception vectors / IDT                         |
//! | [`fault`]     | the parts of fault reporting that depend on the CPU           |
//!
//! Facilities that only some architectures have are exported there (e.x. `smccc` on ARM
//! and `port` on x86)

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "arm")]
mod armv7;
#[cfg(target_arch = "x86_64")]
mod x86_64;

#[cfg(target_arch = "aarch64")]
use aarch64 as current;
#[cfg(target_arch = "arm")]
use armv7 as current;
#[cfg(target_arch = "x86_64")]
use x86_64 as current;

pub use current::{context, cpu, exceptions, fault, mmu, timer};

#[cfg(target_arch = "x86_64")]
pub use current::port;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub use current::smccc;

#[cfg(not(any(target_arch = "aarch64", target_arch = "arm", target_arch = "x86_64")))]
compile_error!("This architecture is currently not supported");