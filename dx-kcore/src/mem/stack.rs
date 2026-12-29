//! Kernel stacks

use dx_arch::arch::mmu;
use dx_arch::sync::IrqSpinLock;
use dx_base::mem::addr::{PhysRange, VirtAddr};

use super::pmm::{self, FRAME_SIZE};

/// Lives at the bottom of a free stack.
struct FreeStack {
    next: Option<VirtAddr>,
    size: usize,
}

struct Stacks {
    /// Where the next new slot starts; `None` until the first one.
    next: Option<VirtAddr>,
    free: Option<VirtAddr>,
}

static STACKS: IrqSpinLock<Stacks> = IrqSpinLock::new(Stacks { next: None, free: None });

pub struct KernelStack {
    bottom: VirtAddr,
    size: usize,
}

impl KernelStack {
    /// A stack of at least `size` bytes
    pub fn new(size: usize) -> Option<KernelStack> {
        let size = size.max(FRAME_SIZE).checked_next_power_of_two()?;
        let mut stacks = STACKS.lock();
        if let Some(bottom) = stacks.take_free(size) {
            return Some(KernelStack { bottom, size });
        }

        let order = (size / FRAME_SIZE).ilog2() as usize;
        let frame = pmm::alloc_frames(order).ok()?;
        let (start, end) = mmu::stack_region();
        let slot = stacks.next.unwrap_or(start);
        // The first page of the slot is the guard, and stays unmapped.
        let bottom = slot.add(FRAME_SIZE);
        let fits = end.as_usize().checked_sub(bottom.as_usize()).is_some_and(|room| room >= size);
        if !fits || mmu::map_stack(bottom, PhysRange::new(frame.addr(), size)).is_err() {
            // The slot is not used again: part of it may have been mapped.
            stacks.next = Some(bottom.add(size.min(end.as_usize().saturating_sub(bottom.as_usize()))));
            let _ = pmm::free_frames(frame, order);
            return None;
        }
        stacks.next = Some(bottom.add(size));
        Some(KernelStack { bottom, size })
    }

    /// The initial stack pointer.
    pub fn top(&self) -> usize {
        self.bottom.as_usize() + self.size
    }
}

impl Stacks {
    /// Unlinks a free stack of exactly `size` bytes.
    fn take_free(&mut self, size: usize) -> Option<VirtAddr> {
        let mut link: *mut Option<VirtAddr> = &raw mut self.free;
        // SAFETY: every link leads to a free stack, mapped and owned by this
        // list, whose `FreeStack` was written when it was freed.
        unsafe {
            while let Some(bottom) = *link {
                let node = bottom.as_mut_ptr::<FreeStack>();
                if (*node).size == size {
                    *link = (*node).next;
                    return Some(bottom);
                }
                link = &raw mut (*node).next;
            }
        }
        None
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        let mut stacks = STACKS.lock();
        let node = FreeStack { next: stacks.free, size: self.size };
        // SAFETY: the stack is mapped, and nothing runs on it any more.
        unsafe { self.bottom.as_mut_ptr::<FreeStack>().write(node) };
        stacks.free = Some(self.bottom);
    }
}
