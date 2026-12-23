//! Physical memory manager.

use dx_base::util::error::impl_error;
use dx_base::mem::addr::{FRAME_SHIFT, PhysAddr, PhysRange};
pub use dx_base::mem::addr::{FRAME_SIZE, PhysFrame};
use dx_arch::arch::mmu;
use dx_base::mem::mmu_error::MmuError;
use dx_arch::sync::IrqSpinLock;

/// Highest supported buddy order.
/// The largest block is `FRAME_SIZE << MAX_ORDER` (currently 16 MiB).
pub const MAX_ORDER: usize = 12;

/// Maximum number of caller-supplied reserved ranges [`init`] accepts.
pub const MAX_RESERVED_RANGES: usize = 15;

/// Returns the frame at raw address `addr`.
#[inline]
fn frame_at(addr: usize) -> PhysFrame {
    PhysFrame::from_addr(PhysAddr::new(addr))
}

/// Returns the raw start address of `frame`.
#[inline]
fn addr_of(frame: PhysFrame) -> usize {
    frame.addr().as_usize()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmmError {
    /// [`init`] was called more than once.
    AlreadyInitialized,
    /// A PMM function other than [`init`] was called before [`init`].
    NotReady,
    /// No usable region had room for the PMM's metadata after excluding the
    /// reserved ranges.
    NoRoomForMetadata,
    /// Every frame is in use, or no free block of the requested order exists.
    OutOfMemory,
    /// [`init`] was given no usable memory at all.
    NoMemory,
    /// Mapping the usable RAM range as identity-mapped normal memory failed.
    MappingFailed(MmuError),
    /// `order` exceeded [`MAX_ORDER`].
    OrderTooLarge,
    /// More than [`MAX_RESERVED_RANGES`] ranges were passed to [`init`].
    TooManyReserveds,
    /// A frame passed to [`free_frames`] was not aligned to its claimed
    /// order, or was already free (double-free).
    InvalidFree,
}

impl_error!(PmmError {
    Self::AlreadyInitialized => "the physical memory manager is already initialized",
    Self::NotReady => "the physical memory manager is not initialized",
    Self::NoRoomForMetadata => "no usable region has room for the manager's metadata",
    Self::OutOfMemory => "out of physical memory",
    Self::NoMemory => "no usable memory",
    Self::MappingFailed(error) => "mapping usable RAM failed: {error}",
    Self::OrderTooLarge => "allocation order too large",
    Self::TooManyReserveds => "too many reserved ranges",
    Self::InvalidFree => "frame freed with the wrong order, or twice",
});

impl From<MmuError> for PmmError {
    fn from(error: MmuError) -> Self {
        Self::MappingFailed(error)
    }
}

/// State of a physical frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameState {
    Allocated,
    Free(u8),
    FreeTail,
}

struct Pmm {
    frame_state: &'static mut [FrameState],
    base_addr: usize,
    base_index: usize,
    free_lists: [Option<PhysFrame>; MAX_ORDER + 1],
    frames_free: usize,
    frames_total: usize,
}

impl Pmm {
    /// Physical address of the free-list link word stored in `frame`'s
    /// first `size_of::<Option<PhysFrame>>()` bytes.
    unsafe fn node_ptr(frame: PhysFrame) -> *mut Option<PhysFrame> {
        addr_of(frame) as *mut Option<PhysFrame>
    }

    fn state_mut(&mut self, frame: PhysFrame) -> &mut FrameState {
        &mut self.frame_state[frame.index() - self.base_index]
    }

    fn state(&self, frame: PhysFrame) -> FrameState {
        self.frame_state[frame.index() - self.base_index]
    }

    fn in_range(&self, frame: PhysFrame) -> bool {
        let idx = frame.index();
        idx >= self.base_index && idx < self.base_index + self.frame_state.len()
    }

    fn push_free(&mut self, order: usize, frame: PhysFrame) {
        // SAFETY: `frame` is identity-mapped RAM managed by the PMM. Exclusive
        // access to `self` prevents concurrent PMM access.
        unsafe { core::ptr::write(Self::node_ptr(frame), self.free_lists[order]) };
        self.free_lists[order] = Some(frame);
        *self.state_mut(frame) = FrameState::Free(order as u8);
        for i in 1..(1usize << order) {
            let tail = frame_at(addr_of(frame) + i * FRAME_SIZE);
            *self.state_mut(tail) = FrameState::FreeTail;
        }
    }

    /// Removes and returns the head of `free_lists[order]`.
    fn pop_free(&mut self, order: usize) -> Option<PhysFrame> {
        let head = self.free_lists[order]?;
        // SAFETY: `head` is a frame linked by `push_free`.
        let next = unsafe { core::ptr::read(Self::node_ptr(head)) };
        self.free_lists[order] = next;
        Some(head)
    }

    /// Removes `target` from `free_lists[order]`.
    fn remove_free(&mut self, order: usize, target: PhysFrame) -> bool {
        let mut cursor = self.free_lists[order];
        let mut prev: Option<PhysFrame> = None;

        while let Some(cur) = cursor {
            // SAFETY: `cur` is a frame linked by this PMM.
            let next = unsafe { core::ptr::read(Self::node_ptr(cur)) };
            if cur == target {
                match prev {
                    // SAFETY: `prev` is a live free-list node linked by this PMM.
                    Some(p) => unsafe { core::ptr::write(Self::node_ptr(p), next) },
                    None => self.free_lists[order] = next,
                }
                return true;
            }
            prev = Some(cur);
            cursor = next;
        }
        false
    }


    fn buddy_of(&self, frame: PhysFrame, order: usize) -> PhysFrame {
        let block_bytes = FRAME_SIZE << order;
        let offset = addr_of(frame) - self.base_addr;
        let buddy_offset = offset ^ block_bytes;
        frame_at(self.base_addr + buddy_offset)
    }

    fn alloc(&mut self, order: usize) -> Option<PhysFrame> {
        // Find the smallest order at least `order` with a free block.
        let found_order = self.free_lists
            .iter()
            .enumerate()
            .skip(order)
            .find_map(|(o, list)| list.is_some().then_some(o));

        let found_order = found_order?;
        let block = self.pop_free(found_order)?;

        // Split the block to the requested order and return each unused upper
        // half to its free list.
        let mut cur_order = found_order;
        let cur_frame = block;
        while cur_order > order {
            cur_order -= 1;
            let half_bytes = FRAME_SIZE << cur_order;
            let buddy = frame_at(addr_of(cur_frame) + half_bytes);
            self.push_free(cur_order, buddy);
        }

        *self.state_mut(cur_frame) = FrameState::Allocated;
        for i in 1..(1usize << order) {
            let tail = frame_at(addr_of(cur_frame) + i * FRAME_SIZE);
            *self.state_mut(tail) = FrameState::Allocated;
        }

        self.frames_free -= 1usize << order;
        Some(cur_frame)
    }

    /// Checks whether `frame` can be freed at `order`.
    fn validate_free(&self, frame: PhysFrame, order: usize) -> Result<(), PmmError> {
        if order > MAX_ORDER {
            return Err(PmmError::OrderTooLarge);
        }
        let offset = addr_of(frame).wrapping_sub(self.base_addr);
        if !self.in_range(frame) || !offset.is_multiple_of(FRAME_SIZE << order)  {
            return Err(PmmError::InvalidFree);
        }
        if matches!(self.state(frame), FrameState::Free(_) | FrameState::FreeTail) {
            return Err(PmmError::InvalidFree);
        }
        Ok(())
    }

    fn free(&mut self, frame: PhysFrame, order: usize) -> Result<(), PmmError> {
        self.validate_free(frame, order)?;

        let mut cur_order = order;
        let mut cur_frame = frame;

        // Merge with a free buddy of the same order while the combined block
        // remains within the managed range.
        while cur_order < MAX_ORDER {
            let buddy = self.buddy_of(cur_frame, cur_order);
            if !self.in_range(buddy) {
                break;
            }
            let buddy_is_free_head = matches!(
                self.state(buddy),
                FrameState::Free(o) if o as usize == cur_order
            );
            if !buddy_is_free_head {
                break;
            }

            self.remove_free(cur_order, buddy);
            // The merged block starts at the lower of the two addresses.
            cur_frame = frame_at(addr_of(cur_frame).min(addr_of(buddy)));
            cur_order += 1;
        }

        self.frames_free += 1usize << order;
        self.push_free(cur_order, cur_frame);
        Ok(())
    }
}

// SAFETY: `frame_state` is the only field that is not `Sync` by default. The
// initializing thread accesses it before publication; afterward, the
// `IrqSpinLock` below protects all access.
unsafe impl Send for Pmm {}

static PMM: IrqSpinLock<Option<Pmm>> = IrqSpinLock::new(None);

/// A frame-aligned `[start, end)` range excluded from the free pool
#[derive(Clone, Copy)]
struct Reserved {
    start: usize,
    end: usize,
}

impl Reserved {
    /// `range` rounded outwards to whole frames.
    fn covering(range: PhysRange) -> Self {
        let range = range.round_out(FRAME_SIZE);
        Self { start: range.start().as_usize(), end: range.end().as_usize() }
    }
}

/// Returns the first frame-aligned address where `len` bytes fit in a region
/// without overlapping any reserved range.
fn find_metadata_area(regions: &[PhysRange], reserved: &[Reserved], len: usize) -> Option<usize> {
    for region in regions {
        let start = align_up(region.start().as_usize(), FRAME_SIZE);
        let end = align_down(region.end().as_usize(), FRAME_SIZE);

        let mut candidate = start;
        'search: while candidate + len <= end {
            for r in reserved {
                if candidate < r.end && r.start < candidate + len {
                    candidate = align_up(r.end, FRAME_SIZE);
                    continue 'search;
                }
            }
            return Some(candidate);
        }
    }
    None
}

/// Initializes the PMM over usable RAM `regions`, excluding `reserved`.
pub fn init(regions: &[PhysRange], reserved: &[PhysRange]) -> Result<(), PmmError> {
    let mut guard = PMM.lock();
    if guard.is_some() {
        return Err(PmmError::AlreadyInitialized);
    }
    if reserved.len() > MAX_RESERVED_RANGES {
        return Err(PmmError::TooManyReserveds);
    }

    // Frame-aligned view of the usable regions and their full span.
    let mut ram_base = usize::MAX;
    let mut ram_end = 0usize;
    let mut frames_total = 0usize;
    for region in regions {
        let start = align_up(region.start().as_usize(), FRAME_SIZE);
        let end = align_down(region.end().as_usize(), FRAME_SIZE);
        if start >= end {
            continue;
        }
        mmu::map_normal(PhysRange::from_bounds(PhysAddr::new(start), PhysAddr::new(end))).map_err(PmmError::MappingFailed)?;
        ram_base = ram_base.min(start);
        ram_end = ram_end.max(end);
        frames_total += (end - start) / FRAME_SIZE;
    }
    if frames_total == 0 {
        return Err(PmmError::NoMemory);
    }

    // Round reserved ranges outwards to whole frames.
    let mut all_reserved: [Reserved; MAX_RESERVED_RANGES + 1] =
        [Reserved { start: 0, end: 0 }; MAX_RESERVED_RANGES + 1];
    for (slot, r) in all_reserved.iter_mut().zip(reserved) {
        *slot = Reserved::covering(*r);
    }
    let reserved_count = reserved.len();

    // Store one state entry per frame in the full span, including holes.
    let span_frames = (ram_end - ram_base) / FRAME_SIZE;
    let meta_len = align_up(span_frames * core::mem::size_of::<FrameState>(), FRAME_SIZE);
    let meta_start = find_metadata_area(regions, &all_reserved[..reserved_count], meta_len)
        .ok_or(PmmError::NoRoomForMetadata)?;
    all_reserved[reserved_count] = Reserved { start: meta_start, end: meta_start + meta_len };
    let all_reserved = &all_reserved[..=reserved_count];

    // SAFETY: this range lies inside a region mapped above and overlaps no
    // reserved range. No other code references it at this point in boot.
    let frame_state: &'static mut [FrameState] = unsafe {
        let ptr = meta_start as *mut FrameState;
        for i in 0..span_frames {
            ptr.add(i).write(FrameState::Allocated);
        }
        core::slice::from_raw_parts_mut(ptr, span_frames)
    };

    let mut pmm = Pmm {
        frame_state,
        base_addr: ram_base,
        base_index: ram_base >> FRAME_SHIFT,
        free_lists: [None; MAX_ORDER + 1],
        frames_free: 0,
        frames_total,
    };

    for region in regions {
        let start = align_up(region.start().as_usize(), FRAME_SIZE);
        let end = align_down(region.end().as_usize(), FRAME_SIZE);
        if start < end {
            free_unreserved_ranges(&mut pmm, start, end, all_reserved);
        }
    }

    *guard = Some(pmm);
    Ok(())
}

/// Adds maximal aligned power-of-two free blocks from `[start, end)` to the
/// buddy free lists, skipping reserved ranges. Alignment is relative to the
/// PMM's base address.
fn free_unreserved_ranges(pmm: &mut Pmm, start: usize, end: usize, reserved: &[Reserved]) {
    let ram_base = pmm.base_addr;
    let mut cursor = start;
    while cursor < end {
        // Find the end of this free run, stopping at a reserved range or the
        // end of the region.
        let mut run_end = end;
        let mut in_reserved = false;
        for r in reserved {
            if cursor >= r.start && cursor < r.end {
                in_reserved = true;
                run_end = r.end;
                break;
            }
            if r.start > cursor && r.start < run_end {
                run_end = r.start;
            }
        }

        if in_reserved {
            cursor = run_end;
            continue;
        }

        let mut addr = cursor;
        while addr < run_end {
            let remaining = run_end - addr;
            let rel_offset = addr - ram_base;
            let align_order = if rel_offset == 0 {
                MAX_ORDER
            } else {
                (rel_offset.trailing_zeros().saturating_sub(FRAME_SHIFT as u32)) as usize
            };
            let size_order = usize::BITS as usize - 1 - remaining.leading_zeros() as usize;
            let size_order = size_order.saturating_sub(FRAME_SHIFT);
            let order = align_order.min(size_order).min(MAX_ORDER);
            let block_bytes = FRAME_SIZE << order;

            pmm.push_free(order, frame_at(addr));
            pmm.frames_free += 1usize << order;
            addr += block_bytes;
        }

        cursor = run_end;
    }
}

/// Allocates `2^order` contiguous [`FRAME_SIZE`]-aligned frames.
pub fn alloc_frames(order: usize) -> Result<PhysFrame, PmmError> {
    if order > MAX_ORDER {
        return Err(PmmError::OrderTooLarge);
    }
    let mut guard = PMM.lock();
    let pmm = guard.as_mut().ok_or(PmmError::NotReady)?;
    pmm.alloc(order).ok_or(PmmError::OutOfMemory)
}

/// Allocates one [`FRAME_SIZE`] frame. Convenience wrapper for `alloc_frames(0)`.
pub fn alloc_frame() -> Result<PhysFrame, PmmError> {
    alloc_frames(0)
}

/// Frees a `2^order`-frame block returned by [`alloc_frames`] with the same
/// `order`.
pub fn free_frames(frame: PhysFrame, order: usize) -> Result<(), PmmError> {
    PMM.lock().as_ref().ok_or(PmmError::NotReady)?.validate_free(frame, order)?;

    // Restore ordinary memory before freeing the block. This runs unlocked:
    // a remap may need a TLB shootdown, which must not be sent with interrupts
    // masked. The block is still allocated, so nobody else can be handed it.
    let block = PhysRange::new(frame.addr(), FRAME_SIZE << order);
    mmu::remap_normal(block).map_err(PmmError::MappingFailed)?;

    // `free` validates again.
    PMM.lock().as_mut().ok_or(PmmError::NotReady)?.free(frame, order)
}

/// Frees one frame returned by [`alloc_frame`].
pub fn free_frame(frame: PhysFrame) -> Result<(), PmmError> {
    free_frames(frame, 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PmmStats {
    /// Frames currently free.
    pub frames_free: usize,
    /// Total frames managed.
    pub frames_total: usize,
}

/// Returns the manager's current [`PmmStats`].
pub fn stats() -> Result<PmmStats, PmmError> {
    let guard = PMM.lock();
    let pmm = guard.as_ref().ok_or(PmmError::NotReady)?;
    Ok(PmmStats { frames_free: pmm.frames_free, frames_total: pmm.frames_total })
}

#[inline]
const fn align_down(addr: usize, align: usize) -> usize {
    addr & !(align - 1)
}

#[inline]
const fn align_up(addr: usize, align: usize) -> usize {
    (addr + align - 1) & !(align - 1)
}