//! Architecture-specific backends.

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

pub mod mmu;
pub mod percpu;
pub mod trap;
pub mod smp_types;

pub use current::{context, cpu, exceptions, fault, smp, timer};

#[cfg(target_arch = "x86_64")]
pub use current::{msr, port};
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub use current::{gic, smccc};

#[cfg(not(any(target_arch = "aarch64", target_arch = "arm", target_arch = "x86_64")))]
compile_error!("This architecture is currently not supported");