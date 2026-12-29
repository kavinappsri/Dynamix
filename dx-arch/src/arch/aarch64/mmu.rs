//! AArch64 setup and maintenance for [`crate::arch::mmu`].

use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering};

use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::mem::mmu_error::MmuError;

use crate::arch::mmu::{KERNEL, Kernel, NORMAL, RODATA, Section, TEXT, TablePool, map_image, phys_to_virt};

pub(crate) use super::paging::Aarch64 as Format;

/// `KERNEL_VMA` in the linker script.
pub(crate) const IMAGE_VIRT_BASE: u64 = 0xFFFF_FFC0_0000_0000;
pub(crate) const DIRECT_MAP_BASE: u64 = 0xFFFF_8000_0000_0000;
pub(crate) const DIRECT_MAP_SIZE: u64 = 1 << 46;
pub(crate) const WINDOW_START: u64 = 0xFFFF_C000_0000_0000;
pub(crate) const WINDOW_END: u64 = 0xFFFF_E000_0000_0000;
pub(crate) const STACKS_START: u64 = 0xFFFF_E000_0000_0000;
pub(crate) const STACKS_END: u64 = 0xFFFF_E800_0000_0000;

/// `TCR_EL1.EPD0`: no table walks through `TTBR0`.
pub(crate) const TCR_EPD0: u64 = 1 << 7;

/// Above this many pages, dropping the whole TLB is cheaper.
const FLUSH_ALL_PAGES: usize = 512;

#[repr(C, align(4096))]
struct Root(UnsafeCell<[u64; 512]>);

// SAFETY: written only through the page-table code, under its lock.
unsafe impl Sync for Root {}

/// The root `activate` installs, and the empty one used while switching.
static KERNEL_ROOT: Root = Root(UnsafeCell::new([0; 512]));
static EMPTY_ROOT: Root = Root(UnsafeCell::new([0; 512]));

/// Difference between the kernel's higher-half virtual and physical addresses.
static KERNEL_VIRTUAL_OFFSET: AtomicU64 = AtomicU64::new(0);

/// The bootstrap tables are part of the image; frames are in the direct map.
pub(crate) fn table_ptr(phys: u64) -> *mut u8 {
    let image = kernel_image_range();
    let phys = PhysAddr::new(phys as usize);
    if image.contains(phys) {
        (phys.as_usize().wrapping_add(KERNEL_VIRTUAL_OFFSET.load(Ordering::Relaxed) as usize)) as *mut u8
    } else {
        phys_to_virt(phys).as_mut_ptr()
    }
}

/// Takes over the `TTBR1` tree that `boot.s` built, which maps the image.
pub(crate) fn init() -> Result<(), MmuError> {
    unsafe extern "C" {
        static _boottables_start: u8;
        static _devicetables_start: u8;
        static _devicetables_end: u8;
    }

    let mut kernel = KERNEL.lock();
    if kernel.is_some() {
        return Err(MmuError::AlreadyInitialized);
    }

    let ttbr1: u64;
    // SAFETY: reading a system register.
    unsafe { asm!("mrs {}, ttbr1_el1", out(reg) ttbr1, options(nostack, nomem)) };
    let root = ttbr1 & 0x0000_FFFF_FFFF_F000;
    // `boot.s` puts the TTBR1 root three pages into `.boottables`.
    let offset = (&raw const _boottables_start as u64 + 3 * 4096).wrapping_sub(root);
    KERNEL_VIRTUAL_OFFSET.store(offset, Ordering::Relaxed);

    let start = (&raw const _devicetables_start as u64).wrapping_sub(offset);
    let end = (&raw const _devicetables_end as u64).wrapping_sub(offset);
    // A fresh tree: the live one cannot safely be rewritten in place.
    let root = image_to_phys(KERNEL_ROOT.0.get() as usize) as u64;
    let mut tables = Kernel::new(Format, root, TablePool::new(start, end));
    map_image(&mut tables)?;
    *kernel = Some(tables);
    Ok(())
}

/// Every physical address this can express is within reach.
pub(crate) fn direct_map_start(lowest_ram: usize) -> usize {
    let _ = lowest_ram;
    0
}

/// Stops `TTBR0` from being walked, so the lower half faults. Per CPU.
pub(crate) fn retire_identity_map() {
    // SAFETY: the kernel runs entirely in the upper half. The register keeps
    // its root, which secondary CPUs need to turn their MMUs on.
    unsafe {
        let tcr: u64;
        asm!("mrs {}, tcr_el1", out(reg) tcr, options(nostack, nomem));
        asm!("msr tcr_el1, {}", "isb", "tlbi vmalle1", "dsb nsh", "isb", in(reg) tcr | TCR_EPD0, options(nostack));
    }
}

/// Whether the hardware can translate `address` for a privileged read.
pub(crate) fn hardware_translates(address: usize) -> bool {
    let par: u64;
    // SAFETY: translating an address accesses nothing.
    unsafe { asm!("at s1e1r, {0}", "isb", "mrs {1}, par_el1", in(reg) address, out(reg) par, options(nostack)) };
    par & 1 == 0
}

pub(crate) fn image_sections() -> [Section; 4] {
    unsafe extern "C" {
        static _kernel_vma_start: u8;
        static _rodata_start: u8;
        static _data_start: u8;
        static _stack_bottom: u8;
        static _kernel_vma_end: u8;
    }
    let text = (&raw const _kernel_vma_start) as usize;
    let rodata = (&raw const _rodata_start) as usize;
    let data = (&raw const _data_start) as usize;
    let stack = (&raw const _stack_bottom) as usize;
    let end = (&raw const _kernel_vma_end) as usize;
    [
        (text, rodata, TEXT),
        (rodata, data, RODATA),
        (data, boot_stack_guard(), NORMAL),
        (stack, end, NORMAL),
    ]
}

pub(crate) fn boot_stack_guard() -> usize {
    unsafe extern "C" {
        static _stack_guard: u8;
    }
    (&raw const _stack_guard) as usize
}

/// Replaces the `boot.s` tables in `TTBR1_EL1`.
///
/// # Safety
/// The tree at `root` must map the image and everything in use.
pub(crate) unsafe fn activate(root: u64) {
    unsafe extern "C" {
        fn dynamix_replace_ttbr1(new: u64, empty: u64);
    }
    let empty = image_to_phys(EMPTY_ROOT.0.get() as usize) as u64;
    // SAFETY: the stub is position independent and identity-mapped, so it can
    // run at its physical address while the upper half is briefly empty.
    unsafe {
        let stub = image_to_phys(dynamix_replace_ttbr1 as *const () as usize);
        let stub = core::mem::transmute::<usize, unsafe extern "C" fn(u64, u64)>(stub);
        publish();
        stub(root, empty);
    }
}

pub(crate) fn publish() {
    // SAFETY: barriers.
    unsafe { asm!("dsb ishst", "isb", options(nostack, preserves_flags)) };
}

/// Invalidates the translations for `[start, start + len)` on every CPU.
pub fn flush_local(start: usize, len: usize) {
    let first = start >> 12;
    let pages = (start + len).div_ceil(4096) - first;
    // SAFETY: TLB maintenance has no effect on memory contents.
    unsafe {
        asm!("dsb ishst", options(nostack, preserves_flags));
        if pages > FLUSH_ALL_PAGES {
            asm!("tlbi vmalle1is", options(nostack, preserves_flags));
        } else {
            for page in first..first + pages {
                asm!("tlbi vaae1is, {}", in(reg) page, options(nostack, preserves_flags));
            }
        }
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

/// Writes back and discards the cached lines of a mapped range.
pub(crate) fn clean_data_cache(start: usize, len: usize) {
    let ctr: u64;
    // SAFETY: reading a system register.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nostack, nomem)) };
    let line = 4usize << ((ctr >> 16) & 0xF);
    for address in (start & !(line - 1)..start + len).step_by(line) {
        // SAFETY: the range is mapped, and cleaning changes no data.
        unsafe { asm!("dc civac, {}", in(reg) address, options(nostack, preserves_flags)) };
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

pub(crate) fn shoot_down(_start: usize, _len: usize) {}

pub fn set_tlb_shootdown_hook(_hook: fn(start: usize, len: usize)) {}

/// Converts a kernel image address to its physical address.
pub(crate) fn image_to_phys(address: usize) -> usize {
    (address as u64).wrapping_sub(KERNEL_VIRTUAL_OFFSET.load(Ordering::Relaxed)) as usize
}

/// Physical range of the kernel image, including its boot stack and tables.
pub fn kernel_image_range() -> PhysRange {
    unsafe extern "C" {
        static _kernel_vma_start: u8;
        static _kernel_vma_end: u8;
    }

    let start = (&raw const _kernel_vma_start) as usize;
    let end = (&raw const _kernel_vma_end) as usize;
    PhysRange::from_bounds(PhysAddr::new(image_to_phys(start)), PhysAddr::new(image_to_phys(end)))
}
