//! The loader's page tables

use core::arch::asm;
use core::cell::UnsafeCell;
use crate::uefi::impl_error;
use crate::uefi::memory_map::MemoryMap;
use crate::uefi::types::{EFI_MEMORY_MAPPED_IO, EFI_MEMORY_MAPPED_IO_PORT_SPACE};

const ENTRIES: usize = 512;
const HUGE_PAGE: u64 = 2 * 1024 * 1024;
const ADDRESS_LIMIT: u64 = 1 << 47;

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const HUGE: u64 = 1 << 7;
const ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;

const CR4_PGE: u64 = 1 << 7;

/// Table pages available
const POOL_PAGES: usize = 256;

#[repr(C, align(4096))]
struct Table([u64; ENTRIES]);

struct Pool(UnsafeCell<[Table; POOL_PAGES]>);

// SAFETY: touched only by `build`, which runs once on the one core
unsafe impl Sync for Pool {}

static POOL: Pool = Pool(UnsafeCell::new([const { Table([0; ENTRIES]) }; POOL_PAGES]));

/// Why the tables could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagingError {
    OutOfTables,
    AddressTooHigh,
    Misaligned,
    Conflict,
}

impl_error!(PagingError {
    Self::OutOfTables => "out of page table space",
    Self::AddressTooHigh => "memory above the addressable range",
    Self::Misaligned => "kernel image is not 2 MiB aligned",
    Self::Conflict => "conflicting mappings",
});

struct Builder {
    used: usize,
}

impl Builder {
    /// zeroed table from the pool
    fn alloc(&mut self) -> Result<u64, PagingError> {
        if self.used == POOL_PAGES {
            return Err(PagingError::OutOfTables);
        }
        let table = unsafe { (POOL.0.get() as *mut Table).add(self.used) };
        self.used += 1;
        // SAFETY: in bounds, handed out once.
        unsafe { core::ptr::write_bytes(table, 0, 1) };
        Ok(table as u64)
    }

    /// The table `parent[index]` points at. created if absent.
    ///
    /// # Safety
    /// `parent` must be a table from the pool.
    unsafe fn next(&mut self, parent: u64, index: usize) -> Result<u64, PagingError> {
        let slot = unsafe { &mut (*(parent as *mut Table)).0[index] };
        if *slot & PRESENT != 0 {
            if *slot & HUGE != 0 {
                return Err(PagingError::Conflict);
            }
            return Ok(*slot & ADDRESS_MASK);
        }
        let child = self.alloc()?;
        *slot = child | PRESENT | WRITABLE;
        Ok(child)
    }

    /// Maps page at `virt` to `phys`
    fn map_huge(&mut self, root: u64, virt: u64, phys: u64) -> Result<(), PagingError> {
        if virt % HUGE_PAGE != 0 || phys % HUGE_PAGE != 0 {
            return Err(PagingError::Misaligned);
        }
        // SAFETY: `root` and everything reached from it come from the pool.
        unsafe {
            let pdpt = self.next(root, ((virt >> 39) & 0x1FF) as usize)?;
            let pd = self.next(pdpt, ((virt >> 30) & 0x1FF) as usize)?;
            let slot = &mut (*(pd as *mut Table)).0[((virt >> 21) & 0x1FF) as usize];
            let wanted = phys | PRESENT | WRITABLE | HUGE;
            if *slot & PRESENT != 0 && *slot != wanted {
                return Err(PagingError::Conflict);
            }
            *slot = wanted;
        }
        Ok(())
    }

    fn map_range(&mut self, root: u64, virt: u64, phys: u64, len: u64) -> Result<(), PagingError> {
        let mut offset = 0;
        while offset < len {
            self.map_huge(root, virt + offset, phys + offset)?;
            offset += HUGE_PAGE;
        }
        Ok(())
    }
}

/// Builds the tables and returns the physical address of the PML4.
///
/// # Safety
/// Must be called once, and the pool must be identity mapped by live page tables
pub unsafe fn build(map: &MemoryMap, kernel_virt: u64, kernel_phys: u64, kernel_len: u64) -> Result<u64, PagingError> {
    let mut builder = Builder { used: 0 };
    let root = builder.alloc()?;

    for entry in map.entries() {
        if entry.number_of_pages == 0
            || entry.ty == EFI_MEMORY_MAPPED_IO
            || entry.ty == EFI_MEMORY_MAPPED_IO_PORT_SPACE
        {
            continue;
        }
        let start = entry.physical_start & !(HUGE_PAGE - 1);
        let end = entry
            .number_of_pages
            .checked_mul(4096)
            .and_then(|len| entry.physical_start.checked_add(len))
            .ok_or(PagingError::AddressTooHigh)?;
        let end = end.checked_add(HUGE_PAGE - 1).ok_or(PagingError::AddressTooHigh)? & !(HUGE_PAGE - 1);
        if end > ADDRESS_LIMIT {
            return Err(PagingError::AddressTooHigh);
        }
        builder.map_range(root, start, start, end - start)?;
    }

    let kernel_len = kernel_len.checked_add(HUGE_PAGE - 1).ok_or(PagingError::AddressTooHigh)? & !(HUGE_PAGE - 1);
    builder.map_range(root, kernel_virt, kernel_phys, kernel_len)?;
    Ok(root)
}

/// Loads `root` into `CR3` and jumps to `entry` with `argument` in `rdi`.
///
/// # Safety
/// `root` must map this code, and `entry` must accessible under those tables
pub unsafe fn enter(root: u64, entry: u64, argument: u64) -> ! {
    // SAFETY: upheld by the caller.
    unsafe {
        let cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        if cr4 & CR4_PGE != 0 {
            asm!("mov cr4, {}", in(reg) cr4 & !CR4_PGE, options(nostack, preserves_flags));
        }
        asm!(
        "mov cr3, {root}",
        "jmp {entry}",
        root = in(reg) root,
        entry = in(reg) entry,
        in("rdi") argument,
        options(noreturn, nostack),
        )
    }
}
