//! The kernel's boot stack, and helpers to run code on it.

use core::cell::UnsafeCell;

/// Size of the boot stack.
pub const BOOT_STACK_SIZE: usize = 128 * 1024;

#[repr(C, align(4096))]
pub struct BootStack(UnsafeCell<[u8; BOOT_STACK_SIZE]>);

// SAFETY: only the core running the kernel entry point uses this stack.
unsafe impl Sync for BootStack {}

pub static BOOT_STACK: BootStack = BootStack(UnsafeCell::new([0; BOOT_STACK_SIZE]));