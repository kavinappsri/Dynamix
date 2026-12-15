//! Boot-time page tables and higher-half transition.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use bootproto::KernelImage;

use crate::arch::mmu::{self, KERNEL_VIRT_BASE, MemKind, PagingError};
use dx_base::mem::addr::{PhysAddr, PhysRange};

const CR4_PGE: u64 = 1 << 7;

static IMAGE_BASE: AtomicU64 = AtomicU64::new(0);
static IMAGE_SIZE: AtomicU64 = AtomicU64::new(0);

/// Result of [`prepare`]: tables are built but not yet loaded.
pub struct Prepared {
    root: u64,
}

/// Physical range of the kernel image, once prepared.
pub fn image_range() -> Option<PhysRange> {
    match IMAGE_BASE.load(Ordering::Acquire) {
        0 => None,
        base => Some(PhysRange::new(PhysAddr::new(base as usize), IMAGE_SIZE.load(Ordering::Relaxed) as usize)),
    }
}

/// Builds the boot tables for the image, without loading them.
///
/// TODO(hardening): Set EFER.NXE, apply per-section permissions, and leave a stack guard page.
///
/// `CR3` is unchanged, so the caller can report errors using the existing mappings.
///
/// # Safety
/// Run once on the kernel image as loaded by firmware.
pub unsafe fn prepare(image: &KernelImage) -> Result<Prepared, PagingError> {
    if mmu::root().is_some() {
        return Err(PagingError::AlreadyInstalled);
    }

    if image.virt_base != KERNEL_VIRT_BASE {
        return Err(PagingError::BadImage);
    }
    mmu::set_virt_offset(image.virt_base.wrapping_sub(image.phys_base));

    let root = mmu::alloc_table()?;
    // SAFETY: `root` was just made by `alloc_table`; the image is the loader's.
    unsafe { mmu::map_range(root, image.virt_base, image.phys_base, image.size, MemKind::Normal)? };

    mmu::install_root(root)?;
    IMAGE_SIZE.store(image.size, Ordering::Relaxed);
    IMAGE_BASE.store(image.phys_base, Ordering::Release);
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
