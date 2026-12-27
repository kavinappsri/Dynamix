//! ARMv7 setup and maintenance for [`crate::arch::mmu`].

use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering};

use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::mem::mmu_error::MmuError;

use crate::arch::mmu::{KERNEL, Kernel, NORMAL, RODATA, Section, TEXT, TablePool, map_image, phys_to_virt};

pub(crate) use super::paging::Armv7 as Format;

/// `KERNEL_VMA` in the linker script.
pub(crate) const IMAGE_VIRT_BASE: u64 = 0xF000_0000;
pub(crate) const DIRECT_MAP_BASE: u64 = 0x8000_0000;
/// RAM past the first 1 GiB is not used.
pub(crate) const DIRECT_MAP_SIZE: u64 = 0x4000_0000;
pub(crate) const WINDOW_START: u64 = 0xC000_0000;
pub(crate) const WINDOW_END: u64 = 0xE000_0000;
pub(crate) const STACKS_START: u64 = 0xE000_0000;
pub(crate) const STACKS_END: u64 = 0xF000_0000;

/// Above this many pages, dropping the whole TLB is cheaper.
const FLUSH_ALL_PAGES: usize = 256;

/// Difference between the kernel's higher-half virtual and physical addresses.
static KERNEL_VIRTUAL_OFFSET: AtomicU32 = AtomicU32::new(0);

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

    let ttbr1: u32;
    // SAFETY: reading a system register.
    unsafe { asm!("mrc p15, 0, {}, c2, c0, 1", out(reg) ttbr1, options(nostack, nomem)) };
    let root = ttbr1 & 0xFFFF_C000;
    let offset = (&raw const _boottables_start as u32 + 0x4000).wrapping_sub(root);
    KERNEL_VIRTUAL_OFFSET.store(offset, Ordering::Relaxed);

    let ttbr0: u32;
    // SAFETY: reading a system register.
    unsafe { asm!("mrc p15, 0, {}, c2, c0, 0", out(reg) ttbr0, options(nostack, nomem)) };
    IDENTITY_TTBR0.store(ttbr0, Ordering::Relaxed);

    let start = (&raw const _devicetables_start as u32).wrapping_sub(offset);
    let end = (&raw const _devicetables_end as u32).wrapping_sub(offset);
    let tables = TablePool::new(u64::from(start), u64::from(end));
    let root = image_to_phys(KERNEL_ROOT.0.get() as usize) as u64;
    let mut live = Kernel::new(Format, root, tables);
    map_image(&mut live)?;
    *kernel = Some(live);
    Ok(())
}

/// The direct map covers 1 GiB, starting where RAM does.
pub(crate) fn direct_map_start(lowest_ram: usize) -> usize {
    // Section aligned, so that the direct map can use sections.
    lowest_ram & !0xF_FFFF
}

#[repr(C, align(16384))]
struct Root(UnsafeCell<[u32; 4096]>);

// SAFETY: written only through the page-table code, under its lock.
unsafe impl Sync for Root {}

/// The `TTBR1` root `activate` installs, and the empty one used while switching.
static KERNEL_ROOT: Root = Root(UnsafeCell::new([0; 4096]));
static EMPTY_ROOT: Root = Root(UnsafeCell::new([0; 4096]));

#[repr(C, align(8192))]
struct EmptyTable([u32; 2048]);

static EMPTY_TTBR0: EmptyTable = EmptyTable([0; 2048]);

static IDENTITY_TTBR0: AtomicU32 = AtomicU32::new(0);

/// What a secondary CPU turns its MMU on with: it is running at a physical
/// address at that moment.
pub(crate) fn identity_ttbr0() -> u32 {
    IDENTITY_TTBR0.load(Ordering::Relaxed)
}

/// Points `TTBR0` at an empty table, so the lower half faults. Per CPU.
pub(crate) fn retire_identity_map() {
    const TABLE_MASK: u32 = 0xFFFF_C000;
    let empty = image_to_phys(EMPTY_TTBR0.0.as_ptr() as usize) as u32;
    // SAFETY: the kernel runs entirely in the upper half. The walk attributes
    // in the low bits are kept.
    unsafe {
        let ttbr0: u32;
        asm!("mrc p15, 0, {}, c2, c0, 0", out(reg) ttbr0, options(nostack, nomem));
        let ttbr0 = empty | (ttbr0 & !TABLE_MASK);
        asm!("mcr p15, 0, {}, c2, c0, 0", "isb", in(reg) ttbr0, options(nostack));
        // TLBIALL
        asm!("mcr p15, 0, {}, c8, c7, 0", "dsb", "isb", in(reg) 0u32, options(nostack));
    }
}

/// Whether the hardware can translate `address` for a privileged read.
pub(crate) fn hardware_translates(address: usize) -> bool {
    let par: u32;
    // ATS1CPR, then read PAR.
    // SAFETY: translating an address accesses nothing.
    unsafe {
        asm!("mcr p15, 0, {0}, c7, c8, 0", "isb", "mrc p15, 0, {1}, c7, c4, 0",
             in(reg) address, out(reg) par, options(nostack));
    }
    par & 1 == 0
}

/// Code, constants, data and the boot stack, as the linker script lays them
/// out. The page between the last two is the boot stack's guard.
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

/// Replaces the `boot.s` tables in `TTBR1`.
///
/// # Safety
/// The tree at `root` must map the image and everything in use.
pub(crate) unsafe fn activate(root: u64) {
    unsafe extern "C" {
        fn dynamix_replace_ttbr1(new: u32, empty: u32);
    }
    let ttbr1: u32;
    // SAFETY: reading a system register.
    unsafe { asm!("mrc p15, 0, {}, c2, c0, 1", out(reg) ttbr1, options(nostack, nomem)) };
    // Keep the walk attributes in the low bits.
    let attributes = ttbr1 & 0x3FFF;
    let empty = image_to_phys(EMPTY_ROOT.0.get() as usize) as u32 | attributes;
    // SAFETY: the stub is position independent and identity-mapped, so it can
    // run at its physical address while the upper half is briefly empty.
    unsafe {
        let stub = image_to_phys(dynamix_replace_ttbr1 as *const () as usize);
        let stub = core::mem::transmute::<usize, unsafe extern "C" fn(u32, u32)>(stub);
        publish();
        stub(root as u32 | attributes, empty);
    }
}

pub(crate) fn publish() {
    // SAFETY: barriers.
    unsafe { asm!("dsb ishst", "isb", options(nostack, preserves_flags)) };
}

pub fn flush_local(start: usize, len: usize) {
    let first = start >> 12;
    let pages = (start + len).div_ceil(4096) - first;
    // SAFETY: TLB maintenance has no effect on memory contents.
    unsafe {
        asm!("dsb ishst", options(nostack, preserves_flags));
        if pages > FLUSH_ALL_PAGES {
            // TLBIALLIS
            asm!("mcr p15, 0, {}, c8, c3, 0", in(reg) 0u32, options(nostack, preserves_flags));
        } else {
            for page in first..first + pages {
                // TLBIMVAAIS: this address in every address space.
                asm!("mcr p15, 0, {}, c8, c3, 3", in(reg) page << 12, options(nostack, preserves_flags));
            }
        }
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

pub(crate) fn clean_data_cache(start: usize, len: usize) {
    let ctr: u32;
    // SAFETY: reading CTR.
    unsafe { asm!("mrc p15, 0, {}, c0, c0, 1", out(reg) ctr, options(nostack, nomem)) };
    let line = 4usize << ((ctr >> 16) & 0xF);
    for address in (start & !(line - 1)..start + len).step_by(line) {
        // DCCIMVAC
        // SAFETY: the range is mapped, and cleaning changes no data.
        unsafe { asm!("mcr p15, 0, {}, c7, c14, 1", in(reg) address, options(nostack, preserves_flags)) };
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb", options(nostack, preserves_flags)) };
}

pub(crate) fn shoot_down(_start: usize, _len: usize) {}

pub fn set_tlb_shootdown_hook(_hook: fn(start: usize, len: usize)) {}

/// Converts a kernel image address to its physical address.
pub(crate) fn image_to_phys(address: usize) -> usize {
    (address as u32).wrapping_sub(KERNEL_VIRTUAL_OFFSET.load(Ordering::Relaxed)) as usize
}

/// Physical range of the kernel image
pub fn kernel_image_range() -> PhysRange {
    unsafe extern "C" {
        static _kernel_vma_start: u8;
        static _kernel_vma_end: u8;
    }

    let start = (&raw const _kernel_vma_start) as usize;
    let end = (&raw const _kernel_vma_end) as usize;
    PhysRange::from_bounds(PhysAddr::new(image_to_phys(start)), PhysAddr::new(image_to_phys(end)))
}
