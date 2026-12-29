//! virtio-blk: QEMU's `-device virtio-blk-device` (or `-pci`).
//!
//! One request is in flight at a time, and data goes through a bounce buffer, so
//! callers' buffers need not be physically contiguous.
//!
//! TODO: several requests in flight, and transfers straight to the caller's
//! pages.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use super::{DESCRIPTOR_DEVICE_WRITES, Port, Queue, Transport};
use crate::driver;
use crate::device::Device;
use crate::device::class::block::{self, BlockDevice, BlockError};
use crate::device::driver::{Match, ProbeError};
use crate::device::provider;
use dx_arch::arch::mmu;
use dx_base::mem::addr::PhysAddr;
use dx_kcore::mem::pmm;
use dx_kcore::runtime::interrupts::{self, IrqStatus};
use dx_kcore::runtime::sched::WaitQueue;
use dx_kcore::runtime::timer;

const FEATURE_READ_ONLY: u32 = 1 << 5;
const FEATURE_BLOCK_SIZE: u32 = 1 << 6;
const FEATURE_FLUSH: u32 = 1 << 9;

// Configuration space
const CONFIG_CAPACITY: usize = 0;
const CONFIG_BLOCK_SIZE: usize = 20;

// Request types and the status the device answers with
const REQUEST_READ: u32 = 0;
const REQUEST_WRITE: u32 = 1;
const REQUEST_FLUSH: u32 = 4;
const STATUS_OK: u8 = 0;
const STATUS_UNSUPPORTED: u8 = 2;

/// Capacity and request positions are in these units, whatever the block size.
const SECTOR_SIZE: usize = 512;
/// The bounce buffer is `2^BOUNCE_ORDER` frames.
const BOUNCE_ORDER: usize = 4;
const BOUNCE_SIZE: usize = pmm::FRAME_SIZE << BOUNCE_ORDER;
/// The request header, and the status byte after it.
const HEADER_SIZE: usize = 16;
const TIMEOUT: Duration = Duration::from_secs(5);

struct VirtioDisk {
    transport: &'static dyn Transport,
    queue: Queue,
    bounce: PhysAddr,
    block_size: usize,
    block_count: u64,
    features: u32,
    irq_driven: AtomicBool,
    /// Set while a request owns the queue and the bounce buffer.
    busy: AtomicBool,
    idle: WaitQueue,
    completion: WaitQueue,
    /// The device stopped answering and may still own our buffers.
    dead: AtomicBool,
}

/// Exclusive use of the queue and buffers.
struct Request<'a>(&'a VirtioDisk);

impl Drop for Request<'_> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
        self.0.idle.notify_one();
    }
}

impl VirtioDisk {
    fn begin_request(&self) -> Result<Request<'_>, BlockError> {
        self.idle.wait_until(|| !self.busy.swap(true, Ordering::Acquire));
        let request = Request(self);
        if self.dead.load(Ordering::Acquire) {
            return Err(BlockError::Timeout);
        }
        Ok(request)
    }

    fn bounce_buffer(&self) -> *mut u8 {
        mmu::phys_to_virt(self.bounce).as_usize() as *mut u8
    }

    /// Waits for the device to hand back the request in flight.
    fn wait_completion(&self) -> bool {
        if self.irq_driven.load(Ordering::Acquire) {
            // Also polls, if this caller cannot sleep.
            return self.completion.wait_until_timeout(Some(TIMEOUT), || self.queue.pop_used().is_some());
        }
        let deadline = timer::now_ns().saturating_add(TIMEOUT.as_nanos() as u64);
        while self.queue.pop_used().is_none() {
            if timer::now_ns() >= deadline {
                return false;
            }
            core::hint::spin_loop();
        }
        true
    }

    /// Runs one request. `data` is how much of the bounce buffer it covers.
    fn run(&self, _owner: &Request<'_>, kind: u32, sector: u64, data: usize) -> Result<(), BlockError> {
        let (header, device_header) = self.queue.scratch();
        let header = header.as_usize() as *mut u8;
        // SAFETY: the scratch area holds the header and status byte, and the
        // caller's `Request` makes them ours.
        let status = unsafe {
            header.cast::<u32>().write_volatile(kind);
            header.add(4).cast::<u32>().write_volatile(0);
            header.add(8).cast::<u64>().write_volatile(sector);
            let status = header.add(HEADER_SIZE);
            status.write_volatile(0xFF);
            status
        };
        let device_status = PhysAddr::new(device_header.as_usize() + HEADER_SIZE);

        // Header, data if any, status.
        let after_header = if data > 0 { 1 } else { 2 };
        self.queue.set_descriptor(0, device_header, HEADER_SIZE as u32, 0, Some(after_header));
        if data > 0 {
            let flags = if kind == REQUEST_READ { DESCRIPTOR_DEVICE_WRITES } else { 0 };
            self.queue.set_descriptor(1, self.bounce, data as u32, flags, Some(2));
        }
        self.queue.set_descriptor(2, device_status, 1, DESCRIPTOR_DEVICE_WRITES, None);
        self.queue.submit(0);
        self.queue.notify(self.transport);

        if !self.wait_completion() {
            self.dead.store(true, Ordering::Release);
            // Stops the device using the buffers.
            self.transport.reset();
            return Err(BlockError::Timeout);
        }
        // SAFETY: as above; the device has finished with it.
        match unsafe { status.read_volatile() } {
            STATUS_OK => Ok(()),
            STATUS_UNSUPPORTED => Err(BlockError::Unsupported),
            _ => Err(BlockError::Io),
        }
    }

    fn sector_of(&self, block: u64) -> u64 {
        block * (self.block_size / SECTOR_SIZE) as u64
    }
}

impl BlockDevice for VirtioDisk {
    fn block_size(&self) -> usize {
        self.block_size
    }

    fn block_count(&self) -> u64 {
        self.block_count
    }

    fn is_read_only(&self) -> bool {
        self.features & FEATURE_READ_ONLY != 0
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())?;
        let mut block = first;
        for chunk in buffer.chunks_mut(BOUNCE_SIZE) {
            let request = self.begin_request()?;
            self.run(&request, REQUEST_READ, self.sector_of(block), chunk.len())?;
            // SAFETY: the bounce buffer holds `BOUNCE_SIZE` bytes, is ours while
            // `request` lives, and cannot overlap the caller's buffer.
            unsafe { core::ptr::copy_nonoverlapping(self.bounce_buffer(), chunk.as_mut_ptr(), chunk.len()) };
            block += (chunk.len() / self.block_size) as u64;
        }
        Ok(())
    }

    fn write_blocks(&self, first: u64, data: &[u8]) -> Result<(), BlockError> {
        if self.is_read_only() {
            return Err(BlockError::ReadOnly);
        }
        self.check_range(first, data.len())?;
        let mut block = first;
        for chunk in data.chunks(BOUNCE_SIZE) {
            let request = self.begin_request()?;
            // SAFETY: as in `read_blocks`.
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), self.bounce_buffer(), chunk.len()) };
            self.run(&request, REQUEST_WRITE, self.sector_of(block), chunk.len())?;
            block += (chunk.len() / self.block_size) as u64;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        // Without the feature the device writes through: nothing is cached.
        if self.features & FEATURE_FLUSH == 0 {
            return Ok(());
        }
        let request = self.begin_request()?;
        self.run(&request, REQUEST_FLUSH, 0, 0)
    }
}

fn on_irq(disk: &VirtioDisk) -> IrqStatus {
    if disk.transport.ack_interrupt() == 0 {
        return IrqStatus::NotMine;
    }
    disk.completion.notify_all();
    IrqStatus::Handled
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    if !interrupts::is_ready() {
        return Err(ProbeError::Defer);
    }
    let transport = provider::get::<Port>(dev.parent().ok_or(ProbeError::Firmware)?)?.0;

    let features = transport.begin_with(FEATURE_READ_ONLY | FEATURE_BLOCK_SIZE | FEATURE_FLUSH)?;
    let config = transport.config();
    let sectors = u64::from(config.read32(CONFIG_CAPACITY)) | u64::from(config.read32(CONFIG_CAPACITY + 4)) << 32;
    let block_size = if features & FEATURE_BLOCK_SIZE != 0 {
        config.read32(CONFIG_BLOCK_SIZE) as usize
    } else {
        SECTOR_SIZE
    };
    if !block_size.is_power_of_two() || !(SECTOR_SIZE..=BOUNCE_SIZE).contains(&block_size) {
        transport.fail();
        return Err(ProbeError::InitFailed);
    }

    let queue = Queue::new(transport, 0).inspect_err(|_| transport.fail())?;
    let bounce = pmm::alloc_frames(BOUNCE_ORDER).map_err(|_| ProbeError::MappingFailed)?.addr();

    let disk: &'static VirtioDisk = Box::leak(Box::new(VirtioDisk {
        transport,
        queue,
        bounce,
        block_size,
        block_count: sectors / (block_size / SECTOR_SIZE) as u64,
        features,
        irq_driven: AtomicBool::new(false),
        busy: AtomicBool::new(false),
        idle: WaitQueue::new(),
        completion: WaitQueue::new(),
        dead: AtomicBool::new(false),
    }));
    if transport.request_irq(dev, Box::new(move || on_irq(disk))) {
        disk.irq_driven.store(true, Ordering::Release);
    }
    transport.finish();

    block::register_static(dev, disk);
    Ok(())
}

driver! {
    name: "virtio-blk",
    matches: [Match::Spawned("virtio,blk")],
    probe: probe,
}
