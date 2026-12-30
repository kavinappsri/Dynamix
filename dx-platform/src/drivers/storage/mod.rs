//! Shared of storage controllers found on PCI
//!
//! DMA is assumed to be cache coherent
//! TODO: cache maintenance for machines where it is not.
//! TODO: several requests in flight, and transfers straight to the caller's
//! pages.

mod ahci;
mod nvme;

use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use dx_arch::arch::mmu;
use dx_base::mem::addr::PhysAddr;
use dx_kcore::mem::pmm;
use dx_kcore::runtime::block::BlockError;
use dx_kcore::runtime::sched::WaitQueue;
use dx_kcore::runtime::timer;

use crate::device::driver::ProbeError;

/// How long a command may take.
const TIMEOUT: Duration = Duration::from_secs(5);
/// The bounce buffer is `2^BOUNCE_ORDER` frames.
const BOUNCE_ORDER: usize = 4;
const BOUNCE_SIZE: usize = pmm::FRAME_SIZE << BOUNCE_ORDER;

/// Zeroed, physically contiguous memory shared with a device. Never freed: the
/// device may still be using it.
#[derive(Clone, Copy)]
struct Dma {
    phys: PhysAddr,
    base: *mut u8,
}

// SAFETY: the memory is ours for good; drivers serialise access to it.
unsafe impl Send for Dma {}
// SAFETY: as above.
unsafe impl Sync for Dma {}

impl Dma {
    fn new(order: usize) -> Result<Dma, ProbeError> {
        let phys = pmm::alloc_frames(order).map_err(|_| ProbeError::MappingFailed)?.addr();
        let base = mmu::phys_to_virt(phys).as_usize() as *mut u8;
        // SAFETY: freshly allocated, direct-mapped frames.
        unsafe { base.write_bytes(0, pmm::FRAME_SIZE << order) };
        Ok(Dma { phys, base })
    }

    /// The address the device uses for byte `offset`.
    fn bus(&self, offset: usize) -> u64 {
        (self.phys.as_usize() + offset) as u64
    }

    /// The `T` at byte `offset`, as the CPU sees it.
    fn at<T>(&self, offset: usize) -> *mut T {
        // SAFETY: callers stay inside the allocation.
        unsafe { self.base.add(offset).cast() }
    }

    fn read<T>(&self, offset: usize) -> T {
        // SAFETY: inside the allocation and aligned.
        unsafe { self.at::<T>(offset).read_volatile() }
    }

    fn write<T>(&self, offset: usize, value: T) {
        // SAFETY: as in `read`.
        unsafe { self.at::<T>(offset).write_volatile(value) }
    }
}

/// Lets one request at a time own a queue and its buffers.
struct Gate {
    busy: AtomicBool,
    idle: WaitQueue,
    /// The device stopped answering.
    dead: AtomicBool,
}

struct Owner<'a>(&'a Gate);

impl Gate {
    const fn new() -> Gate {
        Gate { busy: AtomicBool::new(false), idle: WaitQueue::new(), dead: AtomicBool::new(false) }
    }

    fn enter(&self) -> Result<Owner<'_>, BlockError> {
        self.idle.wait_until(|| !self.busy.swap(true, Ordering::Acquire));
        let owner = Owner(self);
        if self.dead.load(Ordering::Acquire) {
            return Err(BlockError::Timeout);
        }
        Ok(owner)
    }

    fn kill(&self) {
        self.dead.store(true, Ordering::Release);
    }
}

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
        self.0.idle.notify_one();
    }
}

/// Spins until `done` or `limit` passes. For setting hardware up.
fn poll(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = timer::now_ns().saturating_add(limit.as_nanos() as u64);
    while !done() {
        if timer::now_ns() >= deadline {
            // Once more, in case we were preempted past the deadline.
            return done();
        }
        core::hint::spin_loop();
    }
    true
}
