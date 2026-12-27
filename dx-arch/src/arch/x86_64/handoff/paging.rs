//! Boot-time page tables and higher-half transition.

use core::arch::asm;

use bootproto::KernelImage;

use crate::arch::current::mmu::{self, KERNEL_VIRT_BASE};
use dx_base::mem::mmu_error::MmuError;
use dx_base::util::error::impl_error;

const CR4_PGE: u64 = 1 << 7;
/// Makes the kernel respect read-only pages too.
const CR0_WP: u64 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagingError {
    BadImage,
    Mmu(MmuError),
}

impl_error!(PagingError {
    Self::BadImage => "the loader's kernel image does not match this kernel",
    Self::Mmu(MmuError::OutOfTableSpace) => "out of page table space",
    Self::Mmu(_) => "the kernel image could not be mapped",
});

/// Result of [`prepare`]: tables are built but not yet loaded.
pub struct Prepared {
    root: u64,
}

/// Builds the boot tables for the image. Does not activate them
///
/// # Safety
/// Run once on the kernel image as loaded by firmware.
pub unsafe fn prepare(image: &KernelImage) -> Result<Prepared, PagingError> {
    if image.virt_base != KERNEL_VIRT_BASE {
        return Err(PagingError::BadImage);
    }
    let root = mmu::build_image_tables(image.virt_base, image.phys_base, image.size)
        .map_err(PagingError::Mmu)?;
    Ok(Prepared { root })
}

/// Loads the prepared tables
///
/// # Safety
/// `prepared` must come from [`prepare`], and `entry` must be a valid higher-half entry point.
pub unsafe fn activate(prepared: Prepared)  {
    // SAFETY: upheld by the caller.
    unsafe { load_cr3(prepared.root) };
}

/// Loads `root` into `CR3`, also dropping any global TLB entries firmware's
/// tables may have left behind.
unsafe fn load_cr3(root: u64) {
    unsafe {
        let cr0: u64;
        core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nostack, nomem));
        core::arch::asm!("mov cr0, {}", in(reg) cr0 | CR0_WP, options(nostack));
    }
    unsafe {
        let cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        if cr4 & CR4_PGE != 0 {
            asm!("mov cr4, {}", in(reg) cr4 & !CR4_PGE, options(nostack, preserves_flags));
        }
        asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
        if cr4 & CR4_PGE != 0 {
            asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
        }
    }
}
