//! Virtio devices: what they share, whichever bus they are on. [`mmio`] and
//! [`pci`] are the two transports.

#![allow(dead_code)] // Shared code is unused on platforms without virtio.

#[cfg(feature = "driver-virtio-input")]
mod input;
#[cfg(feature = "driver-virtio-blk")]
mod blk;
mod mmio;
#[cfg(feature = "driver-pci")]
mod pci;

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU16, Ordering, fence};

use crate::device::Device;
use crate::device::driver::ProbeError;
use dx_arch::arch::{cpu, mmu};
use dx_base::mem::addr::{PhysAddr, VirtAddr};
use dx_base::util::mmio::Mmio;
use dx_kcore::mem::pmm;
use dx_kcore::runtime::interrupts::IrqStatus;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_FAILED: u32 = 128;

/// Feature bit 32, in the second feature word.
const VERSION_1_WORD: u32 = 1;
const VERSION_1_BIT: u32 = 1;

const DESCRIPTOR_DEVICE_WRITES: u16 = 2;

/// The descriptor continues at its `next` field.
const DESCRIPTOR_NEXT: u16 = 1;

/// Device kinds.
const DEVICE_BLOCK: u32 = 2;
const DEVICE_INPUT: u32 = 18;

pub(crate) type Handler = Box<dyn Fn() -> IrqStatus + Send + Sync>;

/// How a driver reaches a virtio device.
pub(crate) trait Transport: Send + Sync {
    /// Whether the device follows virtio 1.0 and later.
    fn is_modern(&self) -> bool;
    fn status(&self) -> u32;
    fn set_status(&self, status: u32);
    fn device_features(&self, word: u32) -> u32;
    fn set_driver_features(&self, word: u32, features: u32);
    /// Setup only a pre-1.0 device needs.
    fn prepare_legacy(&self) {}

    /// The most entries queue `index` can have; 0 if there is no such queue.
    fn queue_max(&self, index: u16) -> u32;
    /// Hands the device a queue's descriptor table, available and used rings.
    fn setup_queue(&self, index: u16, rings: [u64; 3]) -> Result<(), ProbeError>;
    /// Turns on the queues set up so far, after the interrupt is hooked.
    fn enable_queues(&self) {}
    fn notify(&self, queue: u16);

    /// Reads and acknowledges the interrupt status; zero means it was not this device.
    fn ack_interrupt(&self) -> u32;
    /// The device-specific configuration space.
    fn config(&self) -> Mmio;
    /// Hooks the device's interrupt. `false` leaves the driver to poll.
    fn request_irq(&self, child: &'static Device, handler: Handler) -> bool;

    fn reset(&self) {
        self.set_status(0);
        for _ in 0..10_000 {
            if self.status() == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    /// Resets the device and negotiates no optional features (a modern device
    /// is only asked for `VERSION_1`). Queues can be set up afterwards.
    fn begin(&self) -> Result<(), ProbeError> {
        self.begin_with(0).map(|_| ())
    }

    /// Like [`begin`](Self::begin), also accepting whichever of the `wanted`
    /// features (of the first 32) the device offers, and returns those.
    fn begin_with(&self, wanted: u32) -> Result<u32, ProbeError> {
        self.reset();
        self.set_status(STATUS_ACKNOWLEDGE);
        self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        let features = self.device_features(0) & wanted;

        if !self.is_modern() {
            self.set_driver_features(0, features);
            self.prepare_legacy();
            return Ok(features);
        }
        if self.device_features(VERSION_1_WORD) & VERSION_1_BIT == 0 {
            self.fail();
            return Err(ProbeError::InitFailed);
        }
        self.set_driver_features(0, features);
        self.set_driver_features(VERSION_1_WORD, VERSION_1_BIT);
        self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
        if self.status() & STATUS_FEATURES_OK == 0 {
            self.fail();
            return Err(ProbeError::InitFailed);
        }
        Ok(features)
    }

    /// Tells the device the driver is ready; call once the queues are set up.
    fn finish(&self) {
        self.enable_queues();
        let features_ok = if self.is_modern() { STATUS_FEATURES_OK } else { 0 };
        self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | features_ok | STATUS_DRIVER_OK);
    }

    fn fail(&self) {
        self.set_status(STATUS_FAILED);
    }
}

/// What a transport's device provides to the child that drives it.
#[derive(Clone, Copy)]
pub(crate) struct Port(pub(crate) &'static dyn Transport);

/// The name and id of the child for a virtio device of `kind`, if one is known.
fn child_of(kind: u32) -> Option<(&'static str, &'static str)> {
    match kind {
        DEVICE_BLOCK => Some(("virtio-blk", "virtio,blk")),
        DEVICE_INPUT => Some(("virtio-input", "virtio,input")),
        _ => None,
    }
}

/// Number of entries in each queue.
pub(crate) const QUEUE_SIZE: u16 = 16;

/// Offset where queue buffer space starts.
const SCRATCH_OFFSET: usize = pmm::FRAME_SIZE + 512;

/// Split virtqueue of [`QUEUE_SIZE`] entries, in two frames:
///
/// ```text
/// 0      descriptor table (256 bytes)
/// 256    available ring
/// 4096   used ring            (legacy transports want it page aligned)
/// 4608   scratch space for the driver's buffers
/// ```
pub(crate) struct Queue {
    index: u16,
    base: usize,
    phys: PhysAddr,
    last_used: AtomicU16,
    avail_idx: AtomicU16,
}

impl Queue {
    const AVAIL: usize = 256;
    const USED: usize = pmm::FRAME_SIZE;

    /// Allocates queue `index` and hands it to the device.
    pub(crate) fn new(transport: &dyn Transport, index: u16) -> Result<Queue, ProbeError> {
        if transport.queue_max(index) < u32::from(QUEUE_SIZE) {
            return Err(ProbeError::InitFailed);
        }

        let frame = pmm::alloc_frames(1).map_err(|_| ProbeError::MappingFailed)?;
        // The CPU uses `base`; the device is given `phys`.
        let phys = frame.addr();
        let base = mmu::phys_to_virt(phys).as_usize();
        // SAFETY: two frames from the physical allocator, direct-mapped and ours.
        unsafe { core::ptr::write_bytes(base as *mut u8, 0, 2 * pmm::FRAME_SIZE) };
        let queue = Queue { index, base, phys, last_used: AtomicU16::new(0), avail_idx: AtomicU16::new(0) };

        let device = phys.as_usize() as u64;
        transport.setup_queue(index, [device, device + Self::AVAIL as u64, device + Self::USED as u64])?;
        Ok(queue)
    }

    /// Start of the buffer area after the rings, as the CPU and the device
    /// address it.
    pub(crate) fn scratch(&self) -> (VirtAddr, PhysAddr) {
        let device = PhysAddr::new(self.phys.as_usize() + SCRATCH_OFFSET);
        (VirtAddr::new(self.base + SCRATCH_OFFSET), device)
    }

    /// Sets descriptor `id` to a device-writable buffer.
    pub(crate) fn set_device_buffer(&self, id: u16, buffer: PhysAddr, len: u32) {
        self.set_descriptor(id, buffer, len, DESCRIPTOR_DEVICE_WRITES, None);
    }

    /// Sets descriptor `id`, chained to `next` if there is one.
    pub(crate) fn set_descriptor(&self, id: u16, buffer: PhysAddr, len: u32, flags: u16, next: Option<u16>) {
        debug_assert!(id < QUEUE_SIZE);
        let at = (self.base + usize::from(id % QUEUE_SIZE) * 16) as *mut u8;
        let chain = if next.is_some() { DESCRIPTOR_NEXT } else { 0 };
        // SAFETY: the descriptor lies inside the table.
        unsafe {
            at.cast::<u64>().write_volatile(buffer.as_usize() as u64);
            at.add(8).cast::<u32>().write_volatile(len);
            at.add(12).cast::<u16>().write_volatile(flags | chain);
            at.add(14).cast::<u16>().write_volatile(next.unwrap_or(0));
        }
    }

    /// Makes descriptor `id` available to the device.
    pub(crate) fn submit(&self, id: u16) {
        let slot = self.avail_idx.load(Ordering::Relaxed);
        let ring = (self.base + Self::AVAIL + 4 + 2 * usize::from(slot % QUEUE_SIZE)) as *mut u16;
        let idx = (self.base + Self::AVAIL + 2) as *mut u16;
        // SAFETY: both addresses are inside the available ring.
        unsafe {
            ring.write_volatile(id);
            fence(Ordering::SeqCst);
            idx.write_volatile(slot.wrapping_add(1));
        }
        self.avail_idx.store(slot.wrapping_add(1), Ordering::Relaxed);
    }

    /// Tells the device there is something new in the available ring.
    pub(crate) fn notify(&self, transport: &dyn Transport) {
        // The device must see the ring before it hears about it.
        cpu::write_barrier();
        transport.notify(self.index);
    }

    /// Returns the next completed descriptor and number of bytes written.
    pub(crate) fn pop_used(&self) -> Option<(u16, u32)> {
        fence(Ordering::SeqCst);
        let used = self.base + Self::USED;
        // SAFETY: inside the used ring.
        let device_idx = unsafe { ((used + 2) as *const u16).read_volatile() };
        let last = self.last_used.load(Ordering::Relaxed);
        if device_idx == last {
            return None;
        }

        let element = (used + 4 + 8 * usize::from(last % QUEUE_SIZE)) as *const u32;
        // SAFETY: inside the used ring.
        let (id, len) = unsafe { (element.read_volatile(), element.add(1).read_volatile()) };
        self.last_used.store(last.wrapping_add(1), Ordering::Relaxed);
        // A device naming a descriptor we never made is ignored.
        u16::try_from(id).ok().filter(|id| *id < QUEUE_SIZE).map(|id| (id, len))
    }
}
