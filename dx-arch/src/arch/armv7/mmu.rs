//! ARMv7 post-boot mappings for normal and device memory.

use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::mem::mmu_error::MmuError;
use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering};
use crate::sync::IrqSpinLock;

unsafe extern "C" {
    static _boottables_start: u8;
    static _devicetables_start: u8;
    static _devicetables_end: u8;
}



static TTBR0_ROOT: AtomicU32 = AtomicU32::new(0);
static KERNEL_VIRTUAL_OFFSET: AtomicU32 = AtomicU32::new(0);
static NEXT_FREE_TABLE: AtomicU32 = AtomicU32::new(0);
static TABLE_REGION_END: AtomicU32 = AtomicU32::new(0);
static MMU_STATE_READY: AtomicU32 = AtomicU32::new(0);
/// Serializes page-table edits: they share one root and one bump allocator.
static TABLE_LOCK: IrqSpinLock<()> = IrqSpinLock::new(());



/// Descriptors per 16 KiB L1 table.
const L1_ENTRIES: usize = 4096;
/// Descriptors per 1 KiB L2 table.
const L2_ENTRIES: usize = 256;

/// L1 section descriptor byte size (short-descriptor format).
const L1_SECTION_SIZE: u32 = 1024 * 1024; // 1MB
/// L2 small-page descriptor byte size (short-descriptor format).
const L2_PAGE_SIZE: u32 = 4 * 1024; // 4KB

// Descriptor bit definitions (VMSAv7 short-descriptor format).

/// L1 coarse-table descriptor.
const L1_DESC_TABLE: u32 = 0b01;
/// L1 section descriptor.
const L1_DESC_SECTION: u32 = 0b10;
/// L2 small-page descriptor.
const L2_DESC_SMALL_PAGE: u32 = 0b10;

/// Full read/write access for privileged and unprivileged mappings.
const DESC_AP_FULL_SECTION: u32 = 0b11 << 10;
const DESC_AP_FULL_PAGE: u32 = 0b11 << 4;
/// Shareable section and page attributes.
const DESC_S_SECTION: u32 = 1 << 16;
const DESC_S_PAGE: u32 = 1 << 10;
/// Normal write-back, write-allocate memory attributes.
const DESC_NORMAL_SECTION: u32 = (0b001 << 12) | (1 << 3) | (1 << 2);
const DESC_NORMAL_PAGE: u32 = (0b001 << 6) | (1 << 3) | (1 << 2);
/// Normal non-cacheable memory attributes.
const DESC_NORMAL_NC_SECTION: u32 = 0b001 << 12;
const DESC_NORMAL_NC_PAGE: u32 = 0b001 << 6;
/// Strongly ordered device memory for MMIO.
const DESC_DEVICE: u32 = 0;

/// The descriptor bits that make up a mapping's memory type.
const SECTION_ATTR_MASK: u32 = (0b111 << 12) | (0b11 << 2) | DESC_S_SECTION;
const PAGE_ATTR_MASK: u32 = (0b111 << 6) | (0b11 << 2) | DESC_S_PAGE;



/// Converts a higher-half kernel address to physical.
fn to_phys(address: u32) -> u32 {
    address.wrapping_sub(KERNEL_VIRTUAL_OFFSET.load(Ordering::Relaxed))
}


/// Fixed, 16 KiB-aligned L1 translation table built at boot.
#[repr(C, align(16384))]
struct L1Table([u32; L1_ENTRIES]);

/// 1 KiB-aligned L2 table, allocated on demand from `.devicetables`.
#[repr(C, align(1024))]
struct L2Table([u32; L2_ENTRIES]);

/// Bump allocator for L2 tables in `.devicetables`.
struct TableBumpAllocator {
    next: *mut L2Table,
    end: *mut L2Table,
}

impl TableBumpAllocator {
    fn alloc_table(&mut self) -> Option<*mut L2Table> {
        if self.next >= self.end {
            return None;
        }
        let table = self.next;
        unsafe {
            core::ptr::write_bytes(table, 0, 1);
            self.next = self.next.add(1);
        }
        Some(table)
    }
}

/// Memory type for a mapping.
#[derive(Copy, Clone)]
pub enum MemType {
    Normal,
    NormalNonCacheable,
    Device,
}

impl MemType {
    const fn section_bits(self) -> u32 {
        match self {
            MemType::Normal => DESC_NORMAL_SECTION | DESC_S_SECTION,
            MemType::NormalNonCacheable => DESC_NORMAL_NC_SECTION | DESC_S_SECTION,
            MemType::Device => DESC_DEVICE,
        }
    }

    const fn page_bits(self) -> u32 {
        match self {
            MemType::Normal => DESC_NORMAL_PAGE | DESC_S_PAGE,
            MemType::NormalNonCacheable => DESC_NORMAL_NC_PAGE | DESC_S_PAGE,
            MemType::Device => DESC_DEVICE,
        }
    }
}

/// Maps `[phys_start, phys_start + len)` to `[virt_start, virt_start + len)`.
///
/// Mapping something again with the same memory type does nothing; a different
/// type is a [`MmuError::TypeConflict`] (use `remap_*` to change it).
fn map_range(
    root: &mut L1Table,
    alloc: &mut TableBumpAllocator,
    phys_start: u32,
    virt_start: u32,
    len: u32,
    mem_type: MemType,
) -> Result<(), MmuError> {
    let section_attrs = L1_DESC_SECTION | DESC_AP_FULL_SECTION | mem_type.section_bits();
    let page_attrs = L2_DESC_SMALL_PAGE | DESC_AP_FULL_PAGE | mem_type.page_bits();

    let mut offset = 0u32;
    while offset < len {
        let va = virt_start + offset;
        let pa = phys_start + offset;

        let l1_idx = (va >> 20) as usize;
        let l1_entry = root.0[l1_idx];

        // Already covered by a section: nothing to write, only the type to check.
        if l1_entry & 0b11 == L1_DESC_SECTION {
            if l1_entry & SECTION_ATTR_MASK != section_attrs & SECTION_ATTR_MASK {
                return Err(MmuError::TypeConflict);
            }
            offset += L1_SECTION_SIZE - (va % L1_SECTION_SIZE);
            continue;
        }

        let remaining = len - offset;
        let can_use_section = l1_entry & 0b11 == 0
            && va.is_multiple_of(L1_SECTION_SIZE)
            && pa.is_multiple_of(L1_SECTION_SIZE)
            && remaining >= L1_SECTION_SIZE;

        if can_use_section {
            root.0[l1_idx] = pa | section_attrs;
            offset += L1_SECTION_SIZE;
        } else {
            let l2_table = l2_table_at_or_alloc(root, l1_idx, alloc)?;
            let l2_idx = ((va >> 12) & 0xFF) as usize;
            let l2_entry = l2_table.0[l2_idx];
            if l2_entry & 0b11 != 0 && l2_entry & PAGE_ATTR_MASK != page_attrs & PAGE_ATTR_MASK {
                return Err(MmuError::TypeConflict);
            }
            l2_table.0[l2_idx] = pa | page_attrs;
            offset += L2_PAGE_SIZE;
        }
    }

    Ok(())
}

/// Returns the L2 table at `root.0[idx]`, allocating it if absent.
///
/// # Errors
/// Returns [`MmuError::TypeConflict`] if the slot holds a section, and
/// [`MmuError::OutOfTableSpace`] if the table allocator is exhausted.
fn l2_table_at_or_alloc<'a>(
    root: &mut L1Table,
    idx: usize,
    alloc: &mut TableBumpAllocator,
) -> Result<&'a mut L2Table, MmuError> {
    let entry = root.0[idx];
    let table_ptr = if entry & 0b11 == L1_DESC_TABLE {
        (entry & 0xFFFF_FC00) as *mut L2Table
    } else if entry & 0b11 == 0 {
        let new_table = alloc.alloc_table().ok_or(MmuError::OutOfTableSpace)?;
        root.0[idx] = to_phys(new_table as u32) | L1_DESC_TABLE;
        new_table
    } else {
        // Splitting an existing section is `remap_range`'s job.
        return Err(MmuError::TypeConflict);
    };
    Ok(unsafe { &mut *table_ptr })
}

/// Initializes state from the live `TTBR0` root.
pub fn init() -> Result<(), MmuError> {
    if MMU_STATE_READY.compare_exchange(0, u32::MAX, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err(MmuError::AlreadyInitialized);
    }

    let ttbr0_root: u32;
    let boottables_start: u32;
    let devicetables_start: u32;
    let devicetables_end: u32;
    unsafe {
        asm!("mrc p15, 0, {}, c2, c0, 0", out(reg) ttbr0_root, options(nostack, nomem));
        boottables_start = &raw const _boottables_start as u32;
        devicetables_start = &raw const _devicetables_start as u32;
        devicetables_end = &raw const _devicetables_end as u32;
    }

    // TTBR0's low bits hold walk attributes; the L1 table is 16 KiB-aligned.
    let ttbr0_root = ttbr0_root & 0xFFFF_C000;
    TTBR0_ROOT.store(ttbr0_root, Ordering::Relaxed);
    KERNEL_VIRTUAL_OFFSET.store(boottables_start.wrapping_sub(ttbr0_root), Ordering::Relaxed);
    NEXT_FREE_TABLE.store(devicetables_start, Ordering::Relaxed);
    TABLE_REGION_END.store(devicetables_end, Ordering::Relaxed);
    MMU_STATE_READY.store(1, Ordering::Release);

    Ok(())
}

/// Identity-maps `len` bytes of cacheable memory starting at `phys`.
fn map_normal_raw(phys: u32, len: u32) -> Result<(), MmuError> {
    map_impl(phys, len, MemType::Normal)
}

/// Identity-maps `len` bytes of non-cacheable memory starting at `phys`.
fn map_normal_nc_raw(phys: u32, len: u32) -> Result<(), MmuError> {
    map_impl(phys, len, MemType::NormalNonCacheable)
}

/// Identity-maps `len` bytes of device memory starting at `phys`.
fn map_device_raw(phys: u32, len: u32) -> Result<(), MmuError> {
    map_impl(phys, len, MemType::Device)
}

fn remap_normal_nc_raw(phys: u32, len: u32) -> Result<(), MmuError> {
    remap_impl(phys, len, MemType::NormalNonCacheable)
}

fn remap_normal_raw(phys: u32, len: u32) -> Result<(), MmuError> {
    remap_impl(phys, len, MemType::Normal)
}

fn map_impl(phys: u32, len: u32, mem_type: MemType) -> Result<(), MmuError> {
    if MMU_STATE_READY.load(Ordering::Acquire) != 1 {
        return Err(MmuError::MmuNotReady);
    }
    let _guard = TABLE_LOCK.lock();

    let aligned_phys = phys & !0xFFF;
    let align_adjust = phys - aligned_phys;
    let aligned_len = (len + align_adjust + 0xFFF) & !0xFFF;

    let ttbr0_root_ptr = TTBR0_ROOT.load(Ordering::Relaxed) as *mut L1Table;
    let next = NEXT_FREE_TABLE.load(Ordering::Relaxed) as *mut L2Table;
    let end = TABLE_REGION_END.load(Ordering::Relaxed) as *mut L2Table;

    let (map_result, new_next) = unsafe {
        let mut alloc = TableBumpAllocator { next, end };
        let ttbr0_root = &mut *ttbr0_root_ptr;
        let result = map_range(ttbr0_root, &mut alloc, aligned_phys, aligned_phys, aligned_len, mem_type);
        (result, alloc.next)
    };

    NEXT_FREE_TABLE.store(new_next as u32, Ordering::Relaxed);

    invalidate_range(aligned_phys, aligned_len);
    map_result?;

    Ok(())
}

fn remap_impl(phys: u32, len: u32, mem_type: MemType) -> Result<(), MmuError> {
    if MMU_STATE_READY.load(Ordering::Acquire) != 1 {
        return Err(MmuError::MmuNotReady);
    }
    let _guard = TABLE_LOCK.lock();

    let aligned_phys = phys & !0xFFF;
    let align_adjust = phys - aligned_phys;
    let aligned_len = (len + align_adjust + 0xFFF) & !0xFFF;

    let ttbr0_root_ptr = TTBR0_ROOT.load(Ordering::Relaxed) as *mut L1Table;
    let next = NEXT_FREE_TABLE.load(Ordering::Relaxed) as *mut L2Table;
    let end = TABLE_REGION_END.load(Ordering::Relaxed) as *mut L2Table;

    let (remap_result, new_next) = unsafe {
        let mut alloc = TableBumpAllocator { next, end };
        let ttbr0_root = &mut *ttbr0_root_ptr;
        let result = remap_range(ttbr0_root, &mut alloc, aligned_phys, aligned_len, mem_type);
        (result, alloc.next)
    };

    NEXT_FREE_TABLE.store(new_next as u32, Ordering::Relaxed);

    invalidate_range(aligned_phys, aligned_len);
    remap_result?;

    Ok(())
}

fn remap_range(root: &mut L1Table, alloc: &mut TableBumpAllocator, start: u32, len: u32, mem_type: MemType, ) -> Result<(), MmuError> {
    let new_section_bits = mem_type.section_bits() & SECTION_ATTR_MASK;
    let new_page_bits = mem_type.page_bits() & PAGE_ATTR_MASK;

    let mut offset = 0u32;
    while offset < len {
        let va = start + offset;
        let l1_idx = (va >> 20) as usize;
        let entry = root.0[l1_idx];

        if entry & 0b11 == L1_DESC_SECTION {
            let section_pa = entry & 0xFFF0_0000;
            let section_va = va & !(L1_SECTION_SIZE - 1);
            let remaining_in_section = L1_SECTION_SIZE - (va - section_va);
            let covers_whole_section = section_va == va && len - offset >= L1_SECTION_SIZE;

            if covers_whole_section {
                root.0[l1_idx] = (entry & !SECTION_ATTR_MASK) | new_section_bits;
                offset += L1_SECTION_SIZE;
                continue;
            }

            // Split the section when only part of it is being remapped.
            let old_page_bits = {
                let old_type = section_mem_type(entry);
                old_type.page_bits() & PAGE_ATTR_MASK
            };
            let l2_table = alloc.alloc_table().ok_or(MmuError::OutOfTableSpace)?;
            unsafe {
                for i in 0..L2_ENTRIES {
                    let page_pa = section_pa + (i as u32) * L2_PAGE_SIZE;
                    (*l2_table).0[i] = page_pa | L2_DESC_SMALL_PAGE | DESC_AP_FULL_PAGE | old_page_bits;
                }
            }
            root.0[l1_idx] = to_phys(l2_table as u32) | L1_DESC_TABLE;

            let span_in_section = remaining_in_section.min(len - offset);
            let l2_table = unsafe { &mut *l2_table };
            let mut inner_offset = 0u32;
            while inner_offset < span_in_section {
                let inner_va = va + inner_offset;
                let l2_idx = ((inner_va >> 12) & 0xFF) as usize;
                l2_table.0[l2_idx] = (l2_table.0[l2_idx] & !PAGE_ATTR_MASK) | new_page_bits;
                inner_offset += L2_PAGE_SIZE;
            }
            offset += span_in_section;
        } else if entry & 0b11 == L1_DESC_TABLE {

            let table_ptr = (entry & 0xFFFF_FC00) as *mut L2Table;
            let l2_table = unsafe { &mut *table_ptr };
            let l2_idx = ((va >> 12) & 0xFF) as usize;
            let l2_entry = l2_table.0[l2_idx];
            if l2_entry & 0b11 != L2_DESC_SMALL_PAGE {
                return Err(MmuError::MmuNotReady);
            }
            l2_table.0[l2_idx] = (l2_entry & !PAGE_ATTR_MASK) | new_page_bits;
            offset += L2_PAGE_SIZE;
        } else {

            return Err(MmuError::MmuNotReady);
        }
    }

    Ok(())
}

fn section_mem_type(entry: u32) -> MemType {
    const SECTION_ATTR_MASK: u32 = (0b111 << 12) | (0b11 << 2);
    match entry & SECTION_ATTR_MASK {
        x if x == (DESC_NORMAL_SECTION & SECTION_ATTR_MASK) => MemType::Normal,
        x if x == (DESC_NORMAL_NC_SECTION & SECTION_ATTR_MASK) => MemType::NormalNonCacheable,
        _ => MemType::Device,
    }
}

/// Invalidates TLB entries for every 4KB page in `[start, start + len)`.
fn invalidate_range(start: u32, len: u32) {
    unsafe {
        let mut va = start;
        let end = start + len;
        while va < end {
            // TLBIMVAIS: broadcast to every CPU in the inner-shareable domain.
            asm!("mcr p15, 0, {}, c8, c3, 1", in(reg) va, options(nostack));
            va += L2_PAGE_SIZE;
        }
        asm!("dsb ish", "isb", options(nostack));
    }
}

/// Invalidates the translations for `[start, start + len)`. The
/// inner-shareable operations already reach every CPU, so this is also the
/// whole shootdown.
pub fn flush_local(start: usize, len: usize) {
    invalidate_range(start as u32, len as u32);
}

/// TLB maintenance is broadcast in hardware, so there is nothing to register.
pub fn set_tlb_shootdown_hook(_hook: fn(start: usize, len: usize)) {}

// ---------------------------------------------------------------------------
// Service-facing API (same names and signatures as the other architectures)
// ---------------------------------------------------------------------------

fn raw(range: PhysRange) -> (u32, u32) {
    (range.start().as_usize() as u32, range.len() as u32)
}

/// Maps `range` as device memory.
pub fn map_device(range: PhysRange) -> Result<(), MmuError> {
    let (phys, len) = raw(range);
    map_device_raw(phys, len)
}

/// Maps `range` as ordinary cacheable memory.
pub fn map_normal(range: PhysRange) -> Result<(), MmuError> {
    let (phys, len) = raw(range);
    map_normal_raw(phys, len)
}

/// Maps `range` as non-cacheable memory.
pub fn map_normal_nc(range: PhysRange) -> Result<(), MmuError> {
    let (phys, len) = raw(range);
    map_normal_nc_raw(phys, len)
}

/// Changes an already mapped range to ordinary cacheable memory.
pub fn remap_normal(range: PhysRange) -> Result<(), MmuError> {
    let (phys, len) = raw(range);
    remap_normal_raw(phys, len)
}

/// Changes an already mapped range to non-cacheable memory.
pub fn remap_normal_nc(range: PhysRange) -> Result<(), MmuError> {
    let (phys, len) = raw(range);
    remap_normal_nc_raw(phys, len)
}

/// Converts a kernel virtual address to its physical address.
pub fn va_to_pa(address: usize) -> usize {
    to_phys(address as u32) as usize
}

/// Physical range of the kernel image, including its boot stack and tables.
pub fn kernel_image_range() -> PhysRange {
    unsafe extern "C" {
        static _kernel_vma_start: u8;
        static _kernel_vma_end: u8;
    }

    // This unsafe is actually needed, removing it will raise errors.
    #[allow(unused_unsafe)]
    let (start, end) = unsafe { ((&raw const _kernel_vma_start) as usize, (&raw const _kernel_vma_end) as usize) };
    PhysRange::from_bounds(PhysAddr::new(va_to_pa(start)), PhysAddr::new(va_to_pa(end)))
}

/// Whether the `map_*` functions can be used yet.
pub fn is_ready() -> bool {
    MMU_STATE_READY.load(Ordering::Acquire) == 1
}
