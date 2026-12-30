//! NVMe Driver
//!
//! One admin queue and one I/O queue, shared by every namespace; each namespace
//! becomes a block device.
//!
//! TODO: an I/O queue per core, namespaces with per-block metadata, hot plug,
//! and a shutdown notification before power off.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering, fence};
use core::time::Duration;

use super::{BOUNCE_ORDER, BOUNCE_SIZE, Dma, Gate, Owner, TIMEOUT, poll};
use crate::device::Device;
use crate::device::class::block::{self, BlockDevice, BlockError};
use crate::device::driver::{Match, ProbeError};
use crate::device::pci::PciInterrupt;
use crate::driver;
use dx_arch::arch::cpu;
use dx_base::util::mmio::Mmio;
use dx_kcore::mem::pmm;
use dx_kcore::runtime::interrupts::{self, IrqStatus};
use dx_kcore::runtime::klog::{self, Level, Source};
use dx_kcore::runtime::sched::WaitQueue;

static LOG: Source = Source::new("nvme");

// Controller registers
const CAP: usize = 0x00;
const INTMS: usize = 0x0C;
const INTMC: usize = 0x10;
const CC: usize = 0x14;
const CSTS: usize = 0x1C;
const AQA: usize = 0x24;
const ASQ: usize = 0x28;
const ACQ: usize = 0x30;
const DOORBELLS: usize = 0x1000;

const CC_ENABLE: u32 = 1;
/// 64-byte submissions and 16-byte completions, as powers of two.
const CC_ENTRY_SIZES: u32 = 6 << 16 | 4 << 20;
const CSTS_READY: u32 = 1 << 0;
const CSTS_FATAL: u32 = 1 << 1;

// Admin commands
const CREATE_SUBMISSION_QUEUE: u8 = 0x01;
const CREATE_COMPLETION_QUEUE: u8 = 0x05;
const IDENTIFY: u8 = 0x06;
const SET_FEATURES: u8 = 0x09;
const FEATURE_QUEUE_COUNT: u32 = 0x07;
const IDENTIFY_NAMESPACE: u32 = 0;
const IDENTIFY_CONTROLLER: u32 = 1;
const IDENTIFY_ACTIVE_NAMESPACES: u32 = 2;

// I/O commands
const FLUSH: u8 = 0x00;
const WRITE: u8 = 0x01;
const READ: u8 = 0x02;

const QUEUE_CONTIGUOUS: u32 = 1 << 0;
const QUEUE_INTERRUPTS: u32 = 1 << 1;

/// Entries in each queue; one command is ever in flight.
const ENTRIES: u16 = 16;
const COMMAND_SIZE: usize = 64;
const COMPLETION_SIZE: usize = 16;

// How the interrupt is delivered
const POLLING: u8 = 0;
const LINE: u8 = 1;
const MESSAGE: u8 = 2;

#[derive(Default)]
struct Command {
    opcode: u8,
    namespace: u32,
    prp: [u64; 2],
    /// Command dwords 10 to 12.
    args: [u32; 3],
}

/// A submission queue and the completion queue it reports to.
struct Queue {
    id: usize,
    submissions: Dma,
    completions: Dma,
    tail: AtomicU16,
    head: AtomicU16,
    /// The phase bit a new completion carries: flips every time round.
    phase: AtomicBool,
}

impl Queue {
    fn new(id: usize) -> Result<Queue, ProbeError> {
        Ok(Queue {
            id,
            submissions: Dma::new(0)?,
            completions: Dma::new(0)?,
            tail: AtomicU16::new(0),
            head: AtomicU16::new(0),
            phase: AtomicBool::new(true),
        })
    }

    /// The status dword of the completion at the head, if it is new.
    fn completed(&self) -> Option<u32> {
        let at = usize::from(self.head.load(Ordering::Acquire)) * COMPLETION_SIZE;
        let status = self.completions.read::<u32>(at + 12);
        ((status >> 16 & 1 != 0) == self.phase.load(Ordering::Acquire)).then_some(status)
    }
}

struct Controller {
    regs: Mmio,
    doorbell_stride: usize,
    admin: Queue,
    io: Queue,
    gate: Gate,
    completion: WaitQueue,
    interrupt: AtomicU8,
    /// Where data goes, for identify and for transfers.
    bounce: Dma,
    /// Lists the bounce buffer's pages, for transfers of more than two.
    prp_list: Dma,
}

impl Controller {
    fn doorbell(&self, queue: &Queue, completion: bool) -> usize {
        DOORBELLS + (2 * queue.id + usize::from(completion)) * self.doorbell_stride
    }

    fn disable(&self) -> bool {
        self.regs.write32(CC, self.regs.read32(CC) & !CC_ENABLE);
        poll(TIMEOUT, || self.regs.read32(CSTS) & CSTS_READY == 0)
    }

    /// Runs one command on `queue`.
    fn run(&self, _owner: &Owner<'_>, queue: &Queue, command: Command) -> Result<(), BlockError> {
        let tail = queue.tail.load(Ordering::Relaxed);
        let mut words = [0u32; COMMAND_SIZE / 4];
        // The command id is the slot, which is unique with one in flight.
        words[0] = u32::from(command.opcode) | u32::from(tail) << 16;
        words[1] = command.namespace;
        for (i, address) in command.prp.into_iter().enumerate() {
            words[6 + 2 * i] = address as u32;
            words[7 + 2 * i] = (address >> 32) as u32;
        }
        words[10..13].copy_from_slice(&command.args);
        queue.submissions.write(usize::from(tail) * COMMAND_SIZE, words);

        let tail = (tail + 1) % ENTRIES;
        queue.tail.store(tail, Ordering::Relaxed);
        cpu::write_barrier();
        self.regs.write32(self.doorbell(queue, false), u32::from(tail));

        let done = || queue.completed().is_some();
        // Admin commands only run during setup, and are polled.
        let finished = if queue.id != 0 && self.interrupt.load(Ordering::Acquire) != POLLING {
            self.completion.wait_until_timeout(Some(TIMEOUT), done)
        } else {
            poll(TIMEOUT, done)
        };
        let Some(status) = queue.completed().filter(|_| finished) else {
            self.gate.kill();
            // Stops the controller using our buffers.
            self.disable();
            return Err(BlockError::Timeout);
        };
        fence(Ordering::SeqCst);

        let head = (queue.head.load(Ordering::Relaxed) + 1) % ENTRIES;
        if head == 0 {
            queue.phase.fetch_xor(true, Ordering::Release);
        }
        queue.head.store(head, Ordering::Release);
        self.regs.write32(self.doorbell(queue, true), u32::from(head));
        // The handler masked the line; the completion is gone now.
        if self.interrupt.load(Ordering::Acquire) == LINE {
            self.regs.write32(INTMC, 1);
        }

        // Status code and status code type.
        if status >> 17 & 0x7FF != 0 { Err(BlockError::Io) } else { Ok(()) }
    }

    fn on_irq(&self) -> IrqStatus {
        match self.interrupt.load(Ordering::Acquire) {
            MESSAGE => {}
            // A level-triggered line stays up until the completion is consumed.
            _ if self.admin.completed().is_some() || self.io.completed().is_some() => self.regs.write32(INTMS, 1),
            _ => return IrqStatus::NotMine,
        }
        self.completion.notify_all();
        IrqStatus::Handled
    }

    /// Fills the bounce buffer with an identify structure.
    fn identify(&self, owner: &Owner<'_>, what: u32, namespace: u32) -> Result<(), ProbeError> {
        let command = Command { opcode: IDENTIFY, namespace, prp: [self.bounce.bus(0), 0], args: [what, 0, 0] };
        self.run(owner, &self.admin, command).map_err(|_| ProbeError::InitFailed)
    }

    /// The data pointers for `len` bytes of the bounce buffer.
    fn prp(&self, len: usize) -> [u64; 2] {
        let second = match len {
            _ if len <= pmm::FRAME_SIZE => 0,
            _ if len <= 2 * pmm::FRAME_SIZE => self.bounce.bus(pmm::FRAME_SIZE),
            _ => self.prp_list.bus(0),
        };
        [self.bounce.bus(0), second]
    }
}

struct Namespace {
    controller: &'static Controller,
    id: u32,
    block_size: usize,
    block_count: u64,
    read_only: bool,
    /// Most bytes one command may move.
    max_transfer: usize,
}

impl Namespace {
    fn transfer(&self, owner: &Owner<'_>, opcode: u8, block: u64, len: usize) -> Result<(), BlockError> {
        let command = Command {
            opcode,
            namespace: self.id,
            prp: self.controller.prp(len),
            // Start block, then the count less one.
            args: [block as u32, (block >> 32) as u32, (len / self.block_size) as u32 - 1],
        };
        self.controller.run(owner, &self.controller.io, command)
    }
}

impl BlockDevice for Namespace {
    fn block_size(&self) -> usize {
        self.block_size
    }

    fn block_count(&self) -> u64 {
        self.block_count
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())?;
        let mut block = first;
        for chunk in buffer.chunks_mut(self.max_transfer) {
            let owner = self.controller.gate.enter()?;
            self.transfer(&owner, READ, block, chunk.len())?;
            // SAFETY: the bounce buffer is ours while `owner` lives and holds
            // at least `chunk.len()` bytes.
            unsafe { core::ptr::copy_nonoverlapping(self.controller.bounce.at(0), chunk.as_mut_ptr(), chunk.len()) };
            block += (chunk.len() / self.block_size) as u64;
        }
        Ok(())
    }

    fn write_blocks(&self, first: u64, data: &[u8]) -> Result<(), BlockError> {
        if self.read_only {
            return Err(BlockError::ReadOnly);
        }
        self.check_range(first, data.len())?;
        let mut block = first;
        for chunk in data.chunks(self.max_transfer) {
            let owner = self.controller.gate.enter()?;
            // SAFETY: as in `read_blocks`.
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), self.controller.bounce.at(0), chunk.len()) };
            self.transfer(&owner, WRITE, block, chunk.len())?;
            block += (chunk.len() / self.block_size) as u64;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        let owner = self.controller.gate.enter()?;
        let command = Command { opcode: FLUSH, namespace: self.id, ..Command::default() };
        self.controller.run(&owner, &self.controller.io, command)
    }
}

/// Reads the identify structure of namespace `id`, if we can use it.
fn open_namespace(
    controller: &'static Controller,
    owner: &Owner<'_>,
    id: u32,
    max_transfer: usize,
) -> Result<Option<Namespace>, ProbeError> {
    controller.identify(owner, IDENTIFY_NAMESPACE, id)?;
    let data = &controller.bounce;
    let block_count = data.read::<u64>(0);
    // The formatted LBA size: an index into the format table at byte 128.
    let formatted = data.read::<u8>(26);
    let index = usize::from(formatted & 0xF) | usize::from(formatted >> 5 & 0b11) << 4;
    let format = data.read::<u32>(128 + 4 * index);
    let metadata = format & 0xFFFF;
    let shift = format >> 16 & 0xFF;
    // Byte 99 bit 0: write protected.
    let read_only = data.read::<u8>(99) & 1 != 0;

    if block_count == 0 {
        return Ok(None);
    }
    if metadata != 0 || !(9..=BOUNCE_SIZE.ilog2()).contains(&shift) || 1 << shift > max_transfer {
        klog::log(&LOG, Level::Warn, format_args!("namespace {id}: unsupported block format"));
        return Ok(None);
    }
    Ok(Some(Namespace { controller, id, block_size: 1 << shift, block_count, read_only, max_transfer }))
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    if !interrupts::is_ready() {
        return Err(ProbeError::Defer);
    }
    dev.pci_enable()?;
    let regs = dev.pci_bar(0)?.mmio();

    let capabilities = u64::from(regs.read32(CAP)) | u64::from(regs.read32(CAP + 4)) << 32;
    let max_entries = (capabilities & 0xFFFF) + 1;
    let ready_timeout = Duration::from_millis(500 * (capabilities >> 24 & 0xFF).max(1));
    let doorbell_stride = 4 << (capabilities >> 32 & 0xF);
    // The smallest page the controller takes, as a power of two above 4 KiB.
    let min_page = capabilities >> 48 & 0xF;
    if max_entries < u64::from(ENTRIES) || min_page != 0 {
        return Err(ProbeError::InitFailed);
    }

    let controller: &'static Controller = Box::leak(Box::new(Controller {
        regs,
        doorbell_stride,
        admin: Queue::new(0)?,
        io: Queue::new(1)?,
        gate: Gate::new(),
        completion: WaitQueue::new(),
        interrupt: AtomicU8::new(POLLING),
        bounce: Dma::new(BOUNCE_ORDER)?,
        prp_list: Dma::new(0)?,
    }));
    for page in 1..BOUNCE_SIZE / pmm::FRAME_SIZE {
        controller.prp_list.write((page - 1) * 8, controller.bounce.bus(page * pmm::FRAME_SIZE));
    }

    // Whatever the firmware set up is thrown away.
    if !controller.disable() {
        return Err(ProbeError::InitFailed);
    }
    regs.write32(INTMS, u32::MAX);
    let size = u32::from(ENTRIES - 1);
    regs.write32(AQA, size | size << 16);
    for (register, queue) in [(ASQ, controller.admin.submissions), (ACQ, controller.admin.completions)] {
        regs.write32(register, queue.bus(0) as u32);
        regs.write32(register + 4, (queue.bus(0) >> 32) as u32);
    }
    regs.write32(CC, CC_ENTRY_SIZES | CC_ENABLE);
    let status = || regs.read32(CSTS);
    if !poll(ready_timeout, || status() & (CSTS_READY | CSTS_FATAL) != 0) || status() & CSTS_FATAL != 0 {
        return Err(ProbeError::InitFailed);
    }

    let owner = controller.gate.enter().map_err(|_| ProbeError::InitFailed)?;
    controller.identify(&owner, IDENTIFY_CONTROLLER, 0)?;
    // Byte 77: the largest transfer, as a power of two of pages; 0 is no limit.
    let max_transfer = match controller.bounce.read::<u8>(77) {
        0 => BOUNCE_SIZE,
        shift => pmm::FRAME_SIZE << usize::from(shift).min(BOUNCE_ORDER),
    };

    // MSI and INTx are unmasked through the controller; MSI-X ignores this.
    regs.write32(INTMC, u32::MAX);
    match dev.pci_request_irq(move |_| controller.on_irq()) {
        Ok(PciInterrupt::Line) => controller.interrupt.store(LINE, Ordering::Release),
        Ok(PciInterrupt::Message | PciInterrupt::MessageX) => controller.interrupt.store(MESSAGE, Ordering::Release),
        Err(error) => {
            regs.write32(INTMS, u32::MAX);
            klog::log(&LOG, Level::Info, format_args!("{}: polling ({error})", dev.name()));
        }
    }
    let interrupts = if controller.interrupt.load(Ordering::Acquire) == POLLING { 0 } else { QUEUE_INTERRUPTS };

    let admin = |opcode, prp: u64, args| {
        let command = Command { opcode, prp: [prp, 0], args, ..Command::default() };
        controller.run(&owner, &controller.admin, command).map_err(|_| ProbeError::InitFailed)
    };
    // One queue of each kind; the counts are zero-based.
    admin(SET_FEATURES, 0, [FEATURE_QUEUE_COUNT, 0, 0])?;
    let io = &controller.io;
    let id_and_size = io.id as u32 | size << 16;
    // Completions first: the submission queue names it.
    admin(CREATE_COMPLETION_QUEUE, io.completions.bus(0), [id_and_size, QUEUE_CONTIGUOUS | interrupts, 0])?;
    admin(CREATE_SUBMISSION_QUEUE, io.submissions.bus(0), [id_and_size, QUEUE_CONTIGUOUS | (io.id as u32) << 16, 0])?;

    controller.identify(&owner, IDENTIFY_ACTIVE_NAMESPACES, 0)?;
    // Ascending ids, ended by a zero. Copied out: identifying reuses the buffer.
    let ids: Vec<u32> =
        (0..1024).map(|i| controller.bounce.read::<u32>(i * 4)).take_while(|&id| id != 0).collect();
    let mut namespaces = Vec::new();
    for id in ids {
        namespaces.extend(open_namespace(controller, &owner, id, max_transfer)?);
    }
    drop(owner);

    for namespace in namespaces {
        block::register_static(dev, Box::leak(Box::new(namespace)));
    }
    Ok(())
}

driver! {
    name: "nvme",
    // Mass storage, non-volatile memory, NVM Express.
    matches: [Match::Pci("class:010802")],
    probe: probe,
}
