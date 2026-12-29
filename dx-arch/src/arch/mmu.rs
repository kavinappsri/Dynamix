//! MMU Mapping policy
//!
//! - the direct map: all RAM at a fixed offset, cacheable, never executable. ([`map_normal`])
//! - the dynamic window: device registers and uncached buffers, placed on
//!   demand by [`map_device`] and [`map_normal_nc`].
//! - the stacks: kernel stacks, each above an unmapped guard page.
//! - the kernel image
//!
//! The lower half is left empty for user space
//!
//! Mapping takes a lock. Changing or removing a mapping may also wait for other
//! CPUs, so do that with interrupts enabled.

use dx_base::mem::addr::{PhysAddr, PhysRange, VirtAddr};
use dx_base::mem::mmu_error::MmuError;
pub use dx_base::mem::paging::{Attributes, MemoryType, Protection, Translation};
use dx_base::mem::paging::{AddressSpace, Format as _, PAGE_SIZE, Tables};
use dx_base::mem::window::Window;

use core::sync::atomic::{AtomicUsize, Ordering};

use super::current::mmu as backend;
use crate::sync::IrqSpinLock;

pub use backend::{flush_local, kernel_image_range, set_tlb_shootdown_hook};
#[cfg(target_arch = "x86_64")]
pub use backend::init_this_cpu;

/// Regions the dynamic window can hold at once.
const WINDOW_REGIONS: usize = 256;

/// `virt - phys` in the direct map, and the first physical address it covers.
/// Both are settled by [`init`].
static DIRECT_OFFSET: AtomicUsize = AtomicUsize::new(0);
static DIRECT_START: AtomicUsize = AtomicUsize::new(0);

/// The direct-map address of `phys`. Valid to dereference once mapped.
#[inline]
pub fn phys_to_virt(phys: PhysAddr) -> VirtAddr {
    VirtAddr::new(phys.as_usize().wrapping_add(DIRECT_OFFSET.load(Ordering::Relaxed)))
}

/// The physical address behind a kernel address.
///
/// # Panics
/// If `virt` is not mapped.
pub fn virt_to_phys(virt: VirtAddr) -> PhysAddr {
    let address = virt.as_usize();
    if address as u64 >= backend::IMAGE_VIRT_BASE {
        return PhysAddr::new(backend::image_to_phys(address));
    }
    if (address as u64).wrapping_sub(backend::DIRECT_MAP_BASE) < backend::DIRECT_MAP_SIZE {
        return PhysAddr::new(address.wrapping_sub(DIRECT_OFFSET.load(Ordering::Relaxed)));
    }
    let translation = translate(virt).expect("virt_to_phys of an unmapped address");
    PhysAddr::new(translation.phys as usize)
}

/// The physical addresses the direct map can reach, as `(start, end)`.
pub fn direct_map_window() -> (u64, u64) {
    let start = DIRECT_START.load(Ordering::Relaxed) as u64;
    (start, start + backend::DIRECT_MAP_SIZE)
}

/// Builds the direct map over `ram` and takes the identity map away.
pub fn init(ram: &[PhysRange]) -> Result<(), MmuError> {
    backend::init()?;

    let lowest = ram.iter().filter(|range| !range.is_empty()).map(|range| range.start().as_usize()).min();
    let start = backend::direct_map_start(lowest.ok_or(MmuError::InvalidRange)?);
    DIRECT_START.store(start, Ordering::Relaxed);
    DIRECT_OFFSET.store((backend::DIRECT_MAP_BASE as usize).wrapping_sub(start), Ordering::Relaxed);

    let (first, limit) = direct_map_window();
    for range in ram {
        // RAM beyond the direct map is left alone, here and by the allocator.
        let from = (range.start().as_usize() as u64).max(first);
        let to = (range.end().as_usize() as u64).min(limit);
        if from < to {
            let (from, len) = page_span(from, to - from)?;
            map_direct(from, from + len)?;
        }
    }

    // SAFETY: the new tables map the image and all of RAM.
    unsafe { backend::activate(KERNEL.lock().as_ref().ok_or(MmuError::MmuNotReady)?.root) };
    backend::retire_identity_map();
    Ok(())
}

pub const NORMAL: Attributes = Attributes::new(MemoryType::Normal, Protection::READ_WRITE);
pub const NORMAL_NC: Attributes = Attributes::new(MemoryType::NormalNc, Protection::READ_WRITE);
pub const DEVICE: Attributes = Attributes::new(MemoryType::Device, Protection::READ_WRITE);
/// Code.
pub(crate) const TEXT: Attributes = Attributes::new(MemoryType::Normal, Protection::READ_EXECUTE);
pub(crate) const RODATA: Attributes = Attributes::new(MemoryType::Normal, Protection::READ);

pub(crate) type Section = (usize, usize, Attributes);

/// Maps the image section by section. The gaps between them stay unmapped.
pub(crate) fn map_image(kernel: &mut Kernel) -> Result<(), MmuError> {
    for (start, end, attributes) in backend::image_sections() {
        let phys = backend::image_to_phys(start) as u64;
        kernel.space().map(start as u64, phys, (end - start) as u64, attributes)?;
    }
    Ok(())
}

/// Maps `[from, to)` into the direct map, read-only where it holds the image's
/// code and constants.
fn map_direct(from: u64, to: u64) -> Result<(), MmuError> {
    let [(text, _, _), _, (data, _, _), _] = backend::image_sections();
    let (text, data) = (backend::image_to_phys(text) as u64, backend::image_to_phys(data) as u64);
    let pieces = [
        (from, to.min(text), NORMAL),
        (from.max(text), to.min(data), RODATA),
        (from.max(data), to, NORMAL),
    ];
    with_kernel(|kernel| {
        for (from, to, attributes) in pieces {
            if from < to {
                let virt = phys_to_virt(PhysAddr::new(from as usize)).as_usize() as u64;
                kernel.space().map(virt, from, to - from, attributes)?;
            }
        }
        Ok::<_, MmuError>(())
    })?
}

/// The x86 trampoline loads its GDT from the page it runs in, and the CPU
/// writes to it, so this one is writable and executable while CPUs start.
#[cfg(target_arch = "x86_64")]
const IDENTITY: Attributes = Attributes::new(MemoryType::Normal, Protection::READ_WRITE_EXECUTE);

pub type FrameSource = fn() -> Option<PhysAddr>;

pub(crate) struct TablePool {
    /// What is left of the reserved region.
    next: u64,
    end: u64,
    /// The rest of a frame being carved into tables smaller than a page.
    spare: u64,
    spare_end: u64,
    source: Option<FrameSource>,
}

impl TablePool {
    /// `[start, end)` is the reserved region, page aligned and physical.
    pub(crate) const fn new(start: u64, end: u64) -> Self {
        Self { next: start, end, spare: 0, spare_end: 0, source: None }
    }
}

impl Tables for TablePool {
    fn read(&self, table: u64, index: usize) -> u64 {
        let table = backend::table_ptr(table);
        // SAFETY: the walker only names tables reachable from the live root,
        // and indexes within them.
        unsafe {
            if backend::Format::ENTRY_BYTES == 4 {
                u64::from(table.cast::<u32>().add(index).read_volatile())
            } else {
                table.cast::<u64>().add(index).read_volatile()
            }
        }
    }

    fn write(&mut self, table: u64, index: usize, raw: u64) {
        let table = backend::table_ptr(table);
        // SAFETY: as in `read`; the caller holds the lock. Each entry is stored
        // whole, so a concurrent hardware walk sees the old or the new one.
        unsafe {
            if backend::Format::ENTRY_BYTES == 4 {
                table.cast::<u32>().add(index).write_volatile(raw as u32);
            } else {
                table.cast::<u64>().add(index).write_volatile(raw);
            }
        }
    }

    fn alloc(&mut self, bytes: usize) -> Option<u64> {
        let bytes = bytes as u64;
        if self.spare_end - self.spare < bytes {
            let frame = if self.next < self.end {
                let frame = self.next;
                self.next += PAGE_SIZE;
                frame
            } else {
                (self.source?)()?.as_usize() as u64
            };
            self.spare = frame;
            self.spare_end = frame + PAGE_SIZE;
        }
        let table = self.spare;
        self.spare += bytes;
        // SAFETY: the memory is ours from here on, and `bytes` long.
        unsafe { core::ptr::write_bytes(backend::table_ptr(table), 0, bytes as usize) };
        Some(table)
    }
}

/// The live tables.
pub(crate) struct Kernel {
    pub(crate) format: backend::Format,
    /// The table that translates the upper half.
    pub(crate) root: u64,
    pub(crate) tables: TablePool,
    window: Window<WINDOW_REGIONS>,
}

impl Kernel {
    pub(crate) const fn new(format: backend::Format, root: u64, tables: TablePool) -> Self {
        let window = Window::new(backend::WINDOW_START, backend::WINDOW_END);
        Self { format, root, tables, window }
    }

    pub(crate) fn space(&mut self) -> AddressSpace<'_, backend::Format, TablePool> {
        AddressSpace::new(&self.format, &mut self.tables, self.root)
    }
}

pub(crate) static KERNEL: IrqSpinLock<Option<Kernel>> = IrqSpinLock::new(None);

fn with_kernel<R>(f: impl FnOnce(&mut Kernel) -> R) -> Result<R, MmuError> {
    KERNEL.lock().as_mut().map(f).ok_or(MmuError::MmuNotReady)
}

pub fn is_ready() -> bool {
    KERNEL.lock().is_some()
}

pub fn root_phys() -> Option<u64> {
    KERNEL.lock().as_ref().map(|kernel| kernel.root)
}

/// Lets the page tables grow past their reserved region.
pub fn set_table_source(source: FrameSource) -> Result<(), MmuError> {
    with_kernel(|kernel| kernel.tables.source = Some(source))
}

/// The pages covering `[start, start + len)`, as `(address, length)`.
fn page_span(start: u64, len: u64) -> Result<(u64, u64), MmuError> {
    let end = start
        .checked_add(len)
        .and_then(|end| end.checked_next_multiple_of(PAGE_SIZE))
        .ok_or(MmuError::InvalidRange)?;
    let start = start & !(PAGE_SIZE - 1);
    Ok((start, end - start))
}

fn physical_span(range: PhysRange) -> Result<(u64, u64), MmuError> {
    page_span(range.start().as_usize() as u64, range.len() as u64)
}

/// Maps RAM into the direct map and returns where `range` starts there.
///
/// Mapping something again does nothing.
pub fn map_normal(range: PhysRange) -> Result<VirtAddr, MmuError> {
    let (start, len) = physical_span(range)?;
    let (first, limit) = direct_map_window();
    if start < first || start + len > limit {
        return Err(MmuError::InvalidRange);
    }
    let virt = phys_to_virt(PhysAddr::new(start as usize)).as_usize() as u64;
    let result = with_kernel(|kernel| kernel.space().map(virt, start, len, NORMAL))?;
    // Also on failure: the pages before the failing one are mapped.
    backend::publish();
    result?;
    Ok(phys_to_virt(range.start()))
}

/// Places `range` in the dynamic window, or finds it there.
fn map_window(range: PhysRange, attributes: Attributes) -> Result<VirtAddr, MmuError> {
    let (start, len) = physical_span(range)?;
    let virt = with_kernel(|kernel| {
        if let Some(virt) = kernel.window.acquire(start, len, attributes) {
            return Ok(virt);
        }
        let virt = kernel.window.reserve(start, len, attributes).ok_or(MmuError::OutOfTableSpace)?;
        kernel.space().map(virt, start, len, attributes).inspect_err(|_| {
            kernel.window.retire(virt, len);
            kernel.window.free(virt, len);
        })?;
        Ok::<_, MmuError>(virt)
    })??;
    backend::publish();
    Ok(VirtAddr::new(virt as usize).add(range.start().as_usize() - start as usize))
}

/// Maps device registers and returns where to access them.
pub fn map_device(range: PhysRange) -> Result<VirtAddr, MmuError> {
    map_window(range, DEVICE)
}

/// Maps memory uncached and returns where to access it.
pub fn map_normal_nc(range: PhysRange) -> Result<VirtAddr, MmuError> {
    let (start, len) = physical_span(range)?;
    let (first, limit) = direct_map_window();
    if start >= first && start + len <= limit {
        let alias = phys_to_virt(PhysAddr::new(start as usize));
        if translate(alias).is_some() {
            backend::clean_data_cache(alias.as_usize(), len as usize);
        }
    }
    map_window(range, NORMAL_NC)
}

pub fn map_firmware(range: PhysRange) -> Result<VirtAddr, MmuError> {
    let (start, len) = physical_span(range)?;
    let (first, limit) = direct_map_window();
    let in_ram = start >= first
        && start + len <= limit
        && (start..start + len)
            .step_by(PAGE_SIZE as usize)
            .all(|page| translate(phys_to_virt(PhysAddr::new(page as usize))).is_some());
    if in_ram { Ok(phys_to_virt(range.start())) } else { map_device(range) }
}

/// Whether an access to `address` would translate, as this CPU sees it.
///
/// Unlike [`translate`], this covers the lower half too.
pub fn is_accessible(address: VirtAddr) -> bool {
    backend::hardware_translates(address.as_usize())
}

/// The addresses set aside for kernel stacks, as `[start, end)`.
pub fn stack_region() -> (VirtAddr, VirtAddr) {
    (VirtAddr::new(backend::STACKS_START as usize), VirtAddr::new(backend::STACKS_END as usize))
}

/// Maps the frames of one stack at `virt`, which must be in [`stack_region`].
pub fn map_stack(virt: VirtAddr, frames: PhysRange) -> Result<(), MmuError> {
    let (phys, len) = physical_span(frames)?;
    let virt = virt.as_usize() as u64;
    if virt < backend::STACKS_START || virt + len > backend::STACKS_END {
        return Err(MmuError::InvalidRange);
    }
    let result = with_kernel(|kernel| kernel.space().map(virt, phys, len, NORMAL))?;
    backend::publish();
    Ok(result?)
}

pub fn is_stack_guard(address: usize) -> bool {
    let address = address as u64;
    (backend::STACKS_START..backend::STACKS_END).contains(&address)
        || address.wrapping_sub(backend::boot_stack_guard() as u64) < PAGE_SIZE
}

/// Removes a mapping made by [`map_identity`].
#[cfg(target_arch = "x86_64")]
pub(crate) fn unmap_identity(range: PhysRange) -> Result<(), MmuError> {
    unmap(VirtAddr::new(range.start().as_usize()), range.len())
}

/// Maps `range` at its physical address, in the lower half.
///
/// Only for code that has to run with paging newly enabled, such as a CPU
/// start-up trampoline.
#[cfg(target_arch = "x86_64")]
pub(crate) fn map_identity(range: PhysRange) -> Result<(), MmuError> {
    let (start, len) = physical_span(range)?;
    with_kernel(|kernel| kernel.space().map(start, start, len, IDENTITY))??;
    Ok(())
}

/// Changes the attributes of mapped pages.
///
/// TODO: live entries are rewritten in place, without the break-before-make
/// sequence ARM asks for when a block is split or a memory type changes.
pub fn protect(start: VirtAddr, len: usize, attributes: Attributes) -> Result<(), MmuError> {
    let (start, len) = page_span(start.as_usize() as u64, len as u64)?;
    let changed = {
        let mut guard = KERNEL.lock();
        let kernel = guard.as_mut().ok_or(MmuError::MmuNotReady)?;
        let changed = kernel.space().protect(start, len, attributes)?;
        if changed {
            flush_local(start as usize, len as usize);
            // Lines cached under the old type would otherwise be written back
            // over whatever is stored through the new one.
            if attributes.memory != MemoryType::Normal {
                backend::clean_data_cache(start as usize, len as usize);
            }
        }
        changed
    };
    // Outside the lock: the shootdown waits for the other CPUs, which may be
    // waiting for the lock with interrupts masked.
    if changed {
        backend::shoot_down(start as usize, len as usize);
    }
    Ok(())
}

/// Removes mappings, all of which must exist, however many users they have.
pub fn unmap(start: VirtAddr, len: usize) -> Result<(), MmuError> {
    let (start, len) = page_span(start.as_usize() as u64, len as u64)?;
    {
        let mut guard = KERNEL.lock();
        let kernel = guard.as_mut().ok_or(MmuError::MmuNotReady)?;
        kernel.space().unmap(start, len)?;
        kernel.window.retire(start, len);
        flush_local(start as usize, len as usize);
    }
    finish_unmap(start, len)
}

/// Gives back one use of a mapping made by [`map_device`], [`map_normal_nc`] or
/// [`map_firmware`], with the address and length it was made with. The mapping
/// goes away with its last user. The direct map is permanent, so releasing an
/// address in it does nothing.
///
/// Like [`unmap`], call with interrupts enabled once other CPUs are running.
pub fn release(address: VirtAddr, len: usize) -> Result<(), MmuError> {
    if (address.as_usize() as u64).wrapping_sub(backend::DIRECT_MAP_BASE) < backend::DIRECT_MAP_SIZE {
        return Ok(());
    }
    let (start, len) = page_span(address.as_usize() as u64, len.max(1) as u64)?;
    let (start, len) = {
        let mut guard = KERNEL.lock();
        let kernel = guard.as_mut().ok_or(MmuError::MmuNotReady)?;
        let last = kernel.window.release(start, len).map_err(|()| MmuError::InvalidRange)?;
        let Some((start, len)) = last else { return Ok(()) };
        kernel.space().unmap(start, len)?;
        flush_local(start as usize, len as usize);
        (start, len)
    };
    finish_unmap(start, len)
}

/// The part of an unmap that runs outside the lock.
fn finish_unmap(start: u64, len: u64) -> Result<(), MmuError> {
    backend::shoot_down(start as usize, len as usize);
    // Only now may the addresses be handed out again.
    with_kernel(|kernel| kernel.window.free(start, len))
}

/// Where `address` currently leads.
pub fn translate(address: VirtAddr) -> Option<Translation> {
    KERNEL.lock().as_mut().and_then(|kernel| kernel.space().translate(address.as_usize() as u64))
}
