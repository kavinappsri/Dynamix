//! The kernel's boot stack, and helpers to run code on it.

use core::cell::UnsafeCell;

pub const BOOT_STACK_SIZE: usize = 128 * 1024;

pub const BOOT_STACK_GUARD: usize = 4096;
pub const BOOT_STACK_TOP: usize = BOOT_STACK_GUARD + BOOT_STACK_SIZE;

#[repr(C, align(4096))]
pub struct BootStack(UnsafeCell<[u8; BOOT_STACK_TOP]>);

// SAFETY: only the core running the kernel entry point uses this stack.
unsafe impl Sync for BootStack {}

pub static BOOT_STACK: BootStack = BootStack(UnsafeCell::new([0; BOOT_STACK_TOP]));