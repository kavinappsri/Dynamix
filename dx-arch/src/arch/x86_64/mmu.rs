//! x86_64 setup and maintenance for [`crate::arch::mmu`].

use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

use dx_base::mem::addr::{PhysAddr, PhysRange};
use dx_base::mem::mmu_error::MmuError;
use dx_base::mem::paging::{Format as _, PAGE_SIZE as PAGE};

use super::handoff::stack::{BOOT_STACK, BOOT_STACK_GUARD};
use crate::arch::mmu::{KERNEL, Kernel, NORMAL, RODATA, Section, TEXT, TablePool, map_image, phys_to_virt};

pub(crate) use super::paging::X86_64 as Format;

pub const KERNEL_VIRT_BASE: u64 = 0xFFFF_FFFF_8000_0000;

pub(crate) const PAGE_SIZE: u64 = PAGE;

pub(crate) const IMAGE_VIRT_BASE: u64 = KERNEL_VIRT_BASE;

pub(crate) const DIRECT_MAP_BASE: u64 = 0xFFFF_8000_0000_0000;
pub(crate) const DIRECT_MAP_SIZE: u64 = 1 << 46;
pub(crate) const WINDOW_START: u64 = 0xFFFF_C000_0000_0000;
pub(crate) const WINDOW_END: u64 = 0xFFFF_E000_0000_0000;
pub(crate) const STACKS_START: u64 = 0xFFFF_E000_0000_0000;
pub(crate) const STACKS_END: u64 = 0xFFFF_E800_0000_0000;

/// Above this many pages, dropping the whole TLB is cheaper.
const FLUSH_ALL_PAGES: usize = 64;

/// Table pages reserved in the image, for use before there is a frame source.
const POOL_PAGES: usize = 128;

// IA32_PAT entry 4 is write-combining; entries 0 (WB) and 3 (UC) retain their defaults.
const IA32_PAT: u32 = 0x277;
const PAT_ENTRY4_SHIFT: u32 = 32;
const PAT_TYPE_WC: u64 = 0x01;
const CPUID_1_EDX_PAT: u32 = 1 << 16;
const IA32_EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const CPUID_EXTENDED_EDX_NX: u32 = 1 << 20;

#[repr(C, align(4096))]
struct Pool(UnsafeCell<[u8; POOL_PAGES * PAGE_SIZE as usize]>);

// SAFETY: only reached through `KERNEL`'s table pool, under its lock.
unsafe impl Sync for Pool {}

static POOL: Pool = Pool(UnsafeCell::new([0; POOL_PAGES * PAGE_SIZE as usize]));
static VIRT_OFFSET: AtomicU64 = AtomicU64::new(0);
static IMAGE_BASE: AtomicU64 = AtomicU64::new(0);
static IMAGE_SIZE: AtomicU64 = AtomicU64::new(0);
static READY: AtomicBool = AtomicBool::new(false);
static PAT_WC: AtomicBool = AtomicBool::new(false);

/// Tables in the image are reached through its higher-half mapping, which is
/// all there is while the boot tables are built. Frames are in the direct map.
pub(crate) fn table_ptr(phys: u64) -> *mut u8 {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    let in_image = phys.wrapping_sub(base) < IMAGE_SIZE.load(Ordering::Relaxed);
    if in_image {
        phys.wrapping_add(VIRT_OFFSET.load(Ordering::Relaxed)) as *mut u8
    } else {
        phys_to_virt(PhysAddr::new(phys as usize)).as_mut_ptr()
    }
}

/// Builds the boot tables, which map only the kernel image, and returns the
/// root. Also enables no-execute, which later mappings use.
pub(crate) fn build_image_tables(virt: u64, phys: u64, size: u64) -> Result<u64, MmuError> {
    let mut slot = KERNEL.lock();
    if slot.is_some() {
        return Err(MmuError::AlreadyInitialized);
    }
    let offset = virt.wrapping_sub(phys);
    VIRT_OFFSET.store(offset, Ordering::Release);
    IMAGE_SIZE.store(size, Ordering::Relaxed);
    IMAGE_BASE.store(phys, Ordering::Release);

    let start = (POOL.0.get() as u64).wrapping_sub(offset);
    let format = Format { write_combining: false, no_execute: enable_no_execute() };
    let mut kernel = Kernel::new(format, 0, TablePool::new(start, start + size_of::<Pool>() as u64));
    // Four levels share one table shape, so any level's size will do.
    let entries = Format::LEVELS[0].entries() * Format::ENTRY_BYTES;
    kernel.root = dx_base::mem::paging::Tables::alloc(&mut kernel.tables, entries)
        .ok_or(MmuError::OutOfTableSpace)?;
    // The loader must have loaded at least what the sections cover.
    let [.., (_, end, _)] = image_sections();
    if end as u64 > virt + size.next_multiple_of(PAGE_SIZE) {
        return Err(MmuError::InvalidRange);
    }
    map_image(&mut kernel)?;

    let root = kernel.root;
    *slot = Some(kernel);
    Ok(root)
}

/// Code, constants, and the data on either side of the boot stack's guard.
pub(crate) fn image_sections() -> [Section; 4] {
    unsafe extern "C" {
        static __kernel_start: u8;
        static __rodata_start: u8;
        static __data_start: u8;
        static __kernel_end: u8;
    }
    let text = (&raw const __kernel_start) as usize;
    let rodata = (&raw const __rodata_start) as usize;
    let data = (&raw const __data_start) as usize;
    let end = (&raw const __kernel_end) as usize;
    let guard = boot_stack_guard();
    [
        (text, rodata, TEXT),
        (rodata, data, RODATA),
        (data, guard, NORMAL),
        (guard + BOOT_STACK_GUARD, end, NORMAL),
    ]
}

pub(crate) fn boot_stack_guard() -> usize {
    (&raw const BOOT_STACK) as usize
}

/// The boot tables are already the live ones.
pub(crate) unsafe fn activate(_root: u64) {}

/// Converts a kernel image address to its physical address.
pub(crate) fn image_to_phys(address: usize) -> usize {
    (address as u64).wrapping_sub(VIRT_OFFSET.load(Ordering::Relaxed)) as usize
}

pub fn kernel_image_range() -> PhysRange {
    match IMAGE_BASE.load(Ordering::Acquire) {
        0 => PhysRange::EMPTY,
        base => PhysRange::new(PhysAddr::new(base as usize), IMAGE_SIZE.load(Ordering::Relaxed) as usize),
    }
}

/// Every physical address this can express is within reach.
pub(crate) fn direct_map_start(_lowest_ram: usize) -> usize {
    0
}

pub(crate) fn retire_identity_map() {}

/// Whether the hardware can translate `address`. There is one tree and no
/// instruction to ask with, so this walks it.
pub(crate) fn hardware_translates(address: usize) -> bool {
    crate::arch::mmu::translate(dx_base::mem::addr::VirtAddr::new(address)).is_some()
}

/// x86 keeps tables in cached memory and caches no empty entries.
pub(crate) fn publish() {}

/// What makes other CPUs drop stale translations; see [`set_tlb_shootdown_hook`].
static SHOOTDOWN_HOOK: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

/// Registers the function that invalidates `[start, start + len)` on every
/// other CPU and returns once they have. `invlpg` only reaches the executing
/// CPU, so without it another CPU could keep using a page's old memory type.
pub fn set_tlb_shootdown_hook(hook: fn(start: usize, len: usize)) {
    SHOOTDOWN_HOOK.store(hook as *mut (), Ordering::Release);
}

pub(crate) fn shoot_down(start: usize, len: usize) {
    let hook = SHOOTDOWN_HOOK.load(Ordering::Acquire);
    if !hook.is_null() {
        // SAFETY: only `set_tlb_shootdown_hook` stores here, and it stores a `fn(usize, usize)`.
        let hook = unsafe { core::mem::transmute::<*mut (), fn(usize, usize)>(hook) };
        hook(start, len);
    }
}

/// Invalidates the translations for `[start, start + len)` on this CPU only.
pub fn flush_local(start: usize, len: usize) {
    let page = PAGE_SIZE as usize;
    let first = start & !(page - 1);
    let end = start.saturating_add(len);
    if (end - first).div_ceil(page) > FLUSH_ALL_PAGES {
        // No mapping is global, so reloading CR3 drops them all.
        reload_cr3();
        return;
    }
    for address in (first..end).step_by(page) {
        // SAFETY: invalidating a TLB entry has no memory effects.
        unsafe { asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags)) };
    }
}

fn reload_cr3() {
    // SAFETY: rewriting CR3 with its own value only flushes the TLB.
    unsafe {
        let cr3: u64;
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
        asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
    }
}

/// Writes back and discards the cached lines of a mapped range.
pub(crate) fn clean_data_cache(start: usize, len: usize) {
    const LINE: usize = 64;
    for address in (start & !(LINE - 1)..start + len).step_by(LINE) {
        // SAFETY: the range is mapped, and flushing changes no data.
        unsafe { asm!("clflush [{}]", in(reg) address, options(nostack, preserves_flags)) };
    }
    // SAFETY: a barrier.
    unsafe { asm!("mfence", options(nostack, preserves_flags)) };
}

// ---------------------------------------------------------------------------
// CPU setup
// ---------------------------------------------------------------------------

/// Sets `EFER.NXE` where the CPU allows it, and returns whether it did.
/// Secondary CPUs inherit the bit through the trampoline.
fn enable_no_execute() -> bool {
    let supported = core::arch::x86_64::__cpuid(0x8000_0000).eax >= 0x8000_0001
        && core::arch::x86_64::__cpuid(0x8000_0001).edx & CPUID_EXTENDED_EDX_NX != 0;
    if supported {
        // SAFETY: the CPU has NXE, and setting it changes no existing mapping
        // that leaves bit 63 clear.
        unsafe { wrmsr(IA32_EFER, rdmsr(IA32_EFER) | EFER_NXE) };
    }
    supported
}

unsafe fn rdmsr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    ((high as u64) << 32) | low as u64
}

unsafe fn wrmsr(msr: u32, value: u64) {
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32,
        options(nomem, nostack, preserves_flags))
    };
}

/// Whether the CPU has a PAT to program.
fn pat_supported() -> bool {
    // `__cpuid` is now safe
    core::arch::x86_64::__cpuid(1).edx & CPUID_1_EDX_PAT != 0
}

/// Makes PAT entry 4 write-combining on the calling CPU and flushes its TLB.
///
/// # Safety
/// The CPU must support PAT, and no mapping may use entry 4 for anything else.
unsafe fn program_pat() {
    // SAFETY: forwarded from the caller; the TLB flush is a CR3 reload.
    unsafe {
        let pat = rdmsr(IA32_PAT);
        let pat = (pat & !(0xFFu64 << PAT_ENTRY4_SHIFT)) | (PAT_TYPE_WC << PAT_ENTRY4_SHIFT);
        wrmsr(IA32_PAT, pat);
        // Flush the TLB so no stale entry keeps the old interpretation.
        reload_cr3();
    }
}

/// CPU-side setup on top of the boot tables: programs the PAT so
/// `NormalNc` mappings become write-combining.
pub(crate) fn init() -> Result<(), MmuError> {
    let mut slot = KERNEL.lock();
    let kernel = slot.as_mut().ok_or(MmuError::MmuNotReady)?;
    if READY.swap(true, Ordering::AcqRel) {
        return Err(MmuError::AlreadyInitialized);
    }

    if pat_supported() {
        // SAFETY: PAT is supported; entry 4 is unused by any existing mapping
        // (all of them use entries 0 and 3).
        unsafe { program_pat() };
        PAT_WC.store(true, Ordering::Release);
        kernel.format.write_combining = true;
    }
    Ok(())
}

pub fn init_this_cpu() -> Result<(), MmuError> {
    if !READY.load(Ordering::Acquire) {
        return Err(MmuError::MmuNotReady);
    }
    if PAT_WC.load(Ordering::Acquire) {
        // SAFETY: the boot CPU found PAT support, and the CPUs of one system
        // match. Entry 4 is still unused by any mapping.
        unsafe { program_pat() };
    }
    Ok(())
}
