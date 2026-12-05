//! The x86_64 backend.
//!
//! * `entry`   - `efi_main`, the first Rust code to run, called by UEFI firmware
//! * `handoff` - the one-time transition onto the kernel's own stack and page tables
//! * the rest  - the backend modules every architecture has (see [`crate::arch`])
//!   plus `gdt` and `port`

pub mod cpu;
pub mod exceptions;
pub mod fault;
pub mod mmu;
pub mod port;
pub mod timer;

mod entry;
mod gdt;
mod handoff;
pub mod context;
