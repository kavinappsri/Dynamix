//! AHCI/ SATA disk driver
//!
//! Every port with an ATA disk becomes a block device, using command slot 0.
//!
//! TODO: ATAPI (optical) drives, NCQ, hot plug, port multipliers, and disks
//! without 48-bit addressing.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering, fence};
use core::time::Duration;

use super::{BOUNCE_ORDER, BOUNCE_SIZE, Dma, Gate, Owner, TIMEOUT, poll};
use crate::device::Device;
use crate::device::class::block::{self, BlockDevice, BlockError};
use crate::device::driver::{Match, ProbeError};
use crate::driver;
use dx_arch::arch::cpu;
use dx_base::util::mmio::Mmio;
use dx_kcore::mem::pmm;
use dx_kcore::runtime::interrupts::{self, IrqStatus};
use dx_kcore::runtime::klog::{self, Level, Source};
use dx_kcore::runtime::sched::WaitQueue;

static LOG: Source = Source::new("ahci");

/// The BAR holding the adapter's registers.
const ABAR: usize = 5;

// Adapter registers
const CAP: usize = 0x00;
const GHC: usize = 0x04;
const IS: usize = 0x08;
const PI: usize = 0x0C;
const CAP2: usize = 0x24;
const BOHC: usize = 0x28;
const CAP_64BIT: u32 = 1 << 31;
/// Drives stay powered down until each port is told to spin up.
const CAP_STAGGERED_SPIN_UP: u32 = 1 << 27;
const GHC_INTERRUPTS: u32 = 1 << 1;
const GHC_AHCI: u32 = 1 << 31;
const CAP2_HANDOFF: u32 = 1 << 0;
const BOHC_FIRMWARE_OWNS: u32 = 1 << 0;
const BOHC_OS_OWNS: u32 = 1 << 1;
const BOHC_BUSY: u32 = 1 << 4;

// Port registers, from `0x100 + port * 0x80`
const PORTS: usize = 0x100;
const PORT_SIZE: usize = 0x80;
const PX_CLB: usize = 0x00;
const PX_FB: usize = 0x08;
const PX_IS: usize = 0x10;
const PX_IE: usize = 0x14;
const PX_CMD: usize = 0x18;
const PX_TFD: usize = 0x20;
const PX_SIG: usize = 0x24;
const PX_SSTS: usize = 0x28;
const PX_SERR: usize = 0x30;
const PX_CI: usize = 0x38;

const CMD_START: u32 = 1 << 0;
const CMD_SPIN_UP: u32 = 1 << 1;
const CMD_POWER_ON: u32 = 1 << 2;
const CMD_FIS_ENABLE: u32 = 1 << 4;
const CMD_FIS_RUNNING: u32 = 1 << 14;
const CMD_LIST_RUNNING: u32 = 1 << 15;
const TFD_ERROR: u32 = 1 << 0;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BUSY: u32 = 1 << 7;
/// Interface, host bus and task file errors.
const IS_ERRORS: u32 = 0b1111 << 27;
/// The errors, and the three kinds of FIS that finish a command.
const IE_WANTED: u32 = IS_ERRORS | 0b111;
const SIGNATURE_ATA: u32 = 0x0000_0101;

/// How long a port just told to spin up has to show a link.
const LINK_TIMEOUT: Duration = Duration::from_millis(50);
/// How long a disk has to become ready; spinning up takes a while.
const READY_TIMEOUT: Duration = Duration::from_secs(30);

// ATA commands
const IDENTIFY: u8 = 0xEC;
const READ_DMA_EXT: u8 = 0x25;
const WRITE_DMA_EXT: u8 = 0x35;
const FLUSH_CACHE_EXT: u8 = 0xEA;

// Layout of a port's frame: command list, received FIS, then one command table.
const FIS_OFFSET: usize = 0x400;
const TABLE_OFFSET: usize = 0x500;
const PRDT_OFFSET: usize = TABLE_OFFSET + 0x80;

const FIS_HOST_TO_DEVICE: u8 = 0x27;
/// Length of that FIS in dwords.
const FIS_DWORDS: u32 = 5;
const HEADER_WRITE: u32 = 1 << 6;

struct Port {
    regs: Mmio,
    number: usize,
    memory: Dma,
    bounce: Dma,
    gate: Gate,
    completion: WaitQueue,
    /// Error bits the interrupt handler has taken out of `PxIS`.
    errors: AtomicU32,
    irq_driven: AtomicBool,
}

impl Port {
    /// Stops the command engine and FIS reception.
    fn stop(&self) -> bool {
        for (enable, running) in [(CMD_START, CMD_LIST_RUNNING), (CMD_FIS_ENABLE, CMD_FIS_RUNNING)] {
            self.regs.write32(PX_CMD, self.regs.read32(PX_CMD) & !enable);
            if !poll(TIMEOUT, || self.regs.read32(PX_CMD) & running == 0) {
                return false;
            }
        }
        true
    }

    /// Lets the port receive from the device, and powers the device.
    fn spin_up(&self) {
        let command = self.regs.read32(PX_CMD);
        self.regs.write32(PX_CMD, command | CMD_FIS_ENABLE | CMD_SPIN_UP | CMD_POWER_ON);
    }

    /// Device present and the link up.
    fn linked(&self) -> bool {
        self.regs.read32(PX_SSTS) & 0xF == 3
    }

    fn start(&self) -> bool {
        self.regs.write32(PX_SERR, u32::MAX);
        self.regs.write32(PX_IS, u32::MAX);
        self.spin_up();
        if !poll(READY_TIMEOUT, || self.regs.read32(PX_TFD) & (TFD_BUSY | TFD_DRQ) == 0) {
            return false;
        }
        self.regs.write32(PX_CMD, self.regs.read32(PX_CMD) | CMD_START);
        true
    }

    /// Runs one command on slot 0. `data` is how much of the bounce buffer it
    /// covers.
    fn run(&self, _owner: &Owner<'_>, command: u8, lba: u64, sectors: u16, data: usize) -> Result<(), BlockError> {
        let memory = &self.memory;
        let lba = lba.to_le_bytes();
        let count = sectors.to_le_bytes();
        // `0x80`: this FIS carries a command. `0x40`: LBA addressing.
        let fis: [u8; 20] = [
            FIS_HOST_TO_DEVICE, 0x80, command, 0,
            lba[0], lba[1], lba[2], 0x40,
            lba[3], lba[4], lba[5], 0,
            count[0], count[1], 0, 0,
            0, 0, 0, 0,
        ];
        memory.write(TABLE_OFFSET, fis);

        let entries = u32::from(data > 0);
        if data > 0 {
            memory.write(PRDT_OFFSET, self.bounce.bus(0));
            memory.write(PRDT_OFFSET + 8, 0u32);
            memory.write(PRDT_OFFSET + 12, data as u32 - 1);
        }
        let write = if command == WRITE_DMA_EXT { HEADER_WRITE } else { 0 };
        memory.write(0, FIS_DWORDS | write | entries << 16);
        memory.write(4, 0u32); // bytes transferred, counted by the adapter
        memory.write(8, memory.bus(TABLE_OFFSET));

        self.errors.store(0, Ordering::Release);
        self.regs.write32(PX_IS, u32::MAX);
        cpu::write_barrier();
        self.regs.write32(PX_CI, 1);

        let failed = || (self.errors.load(Ordering::Acquire) | self.regs.read32(PX_IS)) & IS_ERRORS != 0;
        let done = || self.regs.read32(PX_CI) & 1 == 0 || failed();
        let finished = if self.irq_driven.load(Ordering::Acquire) {
            self.completion.wait_until_timeout(Some(TIMEOUT), done)
        } else {
            poll(TIMEOUT, done)
        };
        fence(Ordering::SeqCst);

        if !finished {
            self.gate.kill();
            self.stop();
            return Err(BlockError::Timeout);
        }
        if failed() || self.regs.read32(PX_TFD) & TFD_ERROR != 0 {
            // Restarting the engine clears the failed command.
            if !(self.stop() && self.start()) {
                self.gate.kill();
            }
            return Err(BlockError::Io);
        }
        Ok(())
    }
}

struct Disk {
    port: &'static Port,
    block_size: usize,
    block_count: u64,
}

impl BlockDevice for Disk {
    fn block_size(&self) -> usize {
        self.block_size
    }

    fn block_count(&self) -> u64 {
        self.block_count
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn read_blocks(&self, first: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(first, buffer.len())?;
        let mut block = first;
        for chunk in buffer.chunks_mut(BOUNCE_SIZE) {
            let owner = self.port.gate.enter()?;
            let count = chunk.len() / self.block_size;
            self.port.run(&owner, READ_DMA_EXT, block, count as u16, chunk.len())?;
            // SAFETY: the bounce buffer is ours while `owner` lives and holds
            // at least `chunk.len()` bytes.
            unsafe { core::ptr::copy_nonoverlapping(self.port.bounce.at(0), chunk.as_mut_ptr(), chunk.len()) };
            block += count as u64;
        }
        Ok(())
    }

    fn write_blocks(&self, first: u64, data: &[u8]) -> Result<(), BlockError> {
        self.check_range(first, data.len())?;
        let mut block = first;
        for chunk in data.chunks(BOUNCE_SIZE) {
            let owner = self.port.gate.enter()?;
            let count = chunk.len() / self.block_size;
            // SAFETY: as in `read_blocks`.
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), self.port.bounce.at(0), chunk.len()) };
            self.port.run(&owner, WRITE_DMA_EXT, block, count as u16, chunk.len())?;
            block += count as u64;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        let owner = self.port.gate.enter()?;
        self.port.run(&owner, FLUSH_CACHE_EXT, 0, 0, 0)
    }
}

/// Sets up the port at `number` if an ATA disk is attached to it. `spare` is a
/// frame left over from an empty port.
fn open_port(hba: Mmio, number: usize, spare: &mut Option<Dma>) -> Result<Option<Disk>, ProbeError> {
    let regs = hba.offset(PORTS + number * PORT_SIZE);
    let capabilities = hba.read32(CAP);
    let staggered = capabilities & CAP_STAGGERED_SPIN_UP != 0;
    // Without staggered spin-up every drive is already powered, so no link
    // means no drive.
    if !staggered && regs.read32(PX_SSTS) & 0xF != 3 {
        return Ok(None);
    }

    let wide = capabilities & CAP_64BIT != 0;
    let reachable = |end: u64| wide || end <= u64::from(u32::MAX);
    let memory = match spare.take() {
        Some(frame) => frame,
        None => Dma::new(0)?,
    };
    if !reachable(memory.bus(pmm::FRAME_SIZE)) {
        return Err(ProbeError::MappingFailed);
    }
    let port = Port {
        regs,
        number,
        memory,
        // Allocated once we know there is a disk.
        bounce: memory,
        gate: Gate::new(),
        completion: WaitQueue::new(),
        errors: AtomicU32::new(0),
        irq_driven: AtomicBool::new(false),
    };

    // The firmware's buffers must be let go of before ours are given.
    if !port.stop() {
        return Err(ProbeError::InitFailed);
    }
    regs.write32(PX_IE, 0);
    for (register, address) in [(PX_CLB, memory.bus(0)), (PX_FB, memory.bus(FIS_OFFSET))] {
        regs.write32(register, address as u32);
        regs.write32(register + 4, (address >> 32) as u32);
    }
    port.spin_up();
    if !poll(LINK_TIMEOUT, || port.linked()) {
        // Nothing there. The port lets go of the frame, so it can be reused.
        if port.stop() {
            *spare = Some(memory);
        }
        return Ok(None);
    }
    if !port.start() {
        return Err(ProbeError::InitFailed);
    }
    // Only now can the signature be trusted.
    if regs.read32(PX_SIG) != SIGNATURE_ATA {
        port.stop();
        return Ok(None);
    }

    let bounce = Dma::new(BOUNCE_ORDER)?;
    if !reachable(bounce.bus(BOUNCE_SIZE)) {
        return Err(ProbeError::MappingFailed);
    }
    let port: &'static Port = Box::leak(Box::new(Port { bounce, ..port }));

    let owner = port.gate.enter().map_err(|_| ProbeError::InitFailed)?;
    port.run(&owner, IDENTIFY, 0, 0, 512).map_err(|_| ProbeError::InitFailed)?;
    let word = |index: usize| port.bounce.read::<u16>(index * 2);
    let long = |index: usize, words: usize| (0..words).rev().fold(0u64, |all, i| all << 16 | u64::from(word(index + i)));

    // Word 83 bit 10: 48-bit addressing.
    if word(83) & (1 << 10) == 0 {
        return Err(ProbeError::InitFailed);
    }
    // Word 106 is meaningful if bits 15:14 are `01`; bit 12 says sectors are
    // longer than 512 bytes, with the length in words 117 and 118.
    let block_size = if word(106) & 0xD000 == 0x5000 { long(117, 2) as usize * 2 } else { 512 };
    if !block_size.is_power_of_two() || !(512..=BOUNCE_SIZE).contains(&block_size) {
        return Err(ProbeError::InitFailed);
    }
    let block_count = long(100, 4);
    drop(owner);

    Ok(Some(Disk { port, block_size, block_count }))
}

fn on_irq(hba: Mmio, ports: &[&'static Port]) -> IrqStatus {
    let pending = hba.read32(IS);
    if pending == 0 {
        return IrqStatus::NotMine;
    }
    for port in ports.iter().filter(|port| pending & (1 << port.number) != 0) {
        let status = port.regs.read32(PX_IS);
        port.errors.fetch_or(status & IS_ERRORS, Ordering::Release);
        port.regs.write32(PX_IS, status);
        port.completion.notify_all();
    }
    // Cleared after the ports, which would otherwise set it again.
    hba.write32(IS, pending);
    IrqStatus::Handled
}

/// Asks the firmware to stop using the adapter.
fn take_from_firmware(hba: Mmio) {
    if hba.read32(CAP2) & CAP2_HANDOFF == 0 {
        return;
    }
    hba.write32(BOHC, hba.read32(BOHC) | BOHC_OS_OWNS);
    if !poll(TIMEOUT, || hba.read32(BOHC) & (BOHC_FIRMWARE_OWNS | BOHC_BUSY) == 0) {
        klog::log(&LOG, Level::Warn, format_args!("firmware did not release the adapter"));
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    if !interrupts::is_ready() {
        return Err(ProbeError::Defer);
    }
    dev.pci_enable()?;
    let window = dev.pci_bar(ABAR)?;
    let hba = window.mmio();

    hba.write32(GHC, hba.read32(GHC) | GHC_AHCI);
    take_from_firmware(hba);
    hba.write32(GHC, hba.read32(GHC) & !GHC_INTERRUPTS);

    let implemented = hba.read32(PI);
    let mut disks = Vec::new();
    let mut spare = None;
    for number in (0..32).filter(|number| implemented & (1 << number) != 0) {
        // Registers beyond the BAR belong to nobody.
        if PORTS + (number + 1) * PORT_SIZE > window.len() {
            break;
        }
        // One bad disk must not take the others with it.
        match open_port(hba, number, &mut spare) {
            Ok(Some(disk)) => disks.push(disk),
            Ok(None) => {}
            Err(error) => klog::log(&LOG, Level::Warn, format_args!("{} port {number}: {error}", dev.name())),
        }
    }

    let ports: Vec<&'static Port> = disks.iter().map(|disk| disk.port).collect();
    if !ports.is_empty() {
        let handled = ports.clone();
        match dev.pci_request_irq(move |_| on_irq(hba, &handled)) {
            Ok(_) => {
                hba.write32(IS, u32::MAX);
                for port in ports {
                    port.regs.write32(PX_IS, u32::MAX);
                    port.regs.write32(PX_IE, IE_WANTED);
                    port.irq_driven.store(true, Ordering::Release);
                }
                hba.write32(GHC, hba.read32(GHC) | GHC_INTERRUPTS);
            }
            Err(error) => klog::log(&LOG, Level::Info, format_args!("{}: polling ({error})", dev.name())),
        }
    }

    for disk in disks {
        block::register_static(dev, Box::leak(Box::new(disk)));
    }
    Ok(())
}

driver! {
    name: "ahci",
    // Mass storage, SATA, AHCI.
    matches: [Match::Pci("class:010601")],
    probe: probe,
}
