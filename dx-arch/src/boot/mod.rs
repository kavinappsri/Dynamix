//! The boot path

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
mod fdt;

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

use dx_base::firmware::boot_info::BootInfo;

unsafe extern "Rust" {
    /// The kernel's entry point
    #[link_name = "dynamix_kernel_main"]
    fn kernel_main(boot: &'static mut BootInfo<'static>) -> !;
}

/// Declares the kernel's entry point
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        const _: () = {
            #[unsafe(export_name = "dynamix_kernel_main")]
            extern "Rust" fn __dynamix_kernel_main(boot: &'static mut $crate::__dx_base::firmware::boot_info::BootInfo<'static>) -> ! {
                let main: fn(&'static mut $crate::__dx_base::firmware::boot_info::BootInfo<'static>) -> ! = $main;
                main(boot)
            }
        };
    };
}

/// Where `BootInfo` lives 
struct BootInfoSlot(UnsafeCell<MaybeUninit<BootInfo<'static>>>);

// SAFETY: written once by the boot core before the kernel starts; afterwards
// only the single `&'static mut` from `stored` exists.
unsafe impl Sync for BootInfoSlot {}

static BOOT_INFO: BootInfoSlot = BootInfoSlot(UnsafeCell::new(MaybeUninit::uninit()));
static STORED: AtomicBool = AtomicBool::new(false);

/// Moves `boot` into the slot. May only be called once.
pub(crate) fn store(boot: BootInfo<'static>) {
    assert!(!STORED.swap(true, Ordering::AcqRel), "boot info stored twice");
    // SAFETY: the flag above makes this the only writer, before any reader.
    unsafe { (*BOOT_INFO.0.get()).write(boot) };
}

/// The stored boot info.
///
/// # Safety
/// [`store`] must have run, and the returned reference must be the only one alive
pub(crate) unsafe fn stored() -> &'static mut BootInfo<'static> {
    // SAFETY: upheld by the caller.
    unsafe { (*BOOT_INFO.0.get()).assume_init_mut() }
}

/// Calls the kernel's entry point with the stored boot info.
///
/// # Safety
/// [`store`] must have run and the boot info must be complete.
pub(crate) unsafe fn enter_kernel() -> ! {
    // SAFETY: upheld by the caller; the kernel's entry point never returns.
    unsafe { kernel_main(stored()) }
}
