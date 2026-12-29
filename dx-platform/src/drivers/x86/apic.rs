//! x86_64 local and I/O APIC interrupt controller.
//!
//! Limitations: routes device interrupts only to the boot core; a fixed number of
//! MSI vectors, no NMI wiring, IMCR, or TSC-deadline mode.

use dx_arch::arch::msr;

use crate::device::class::interrupt_controller::{
    Claim, InterruptController, IpiTarget, Irq, IrqError, MessageIrq, Polarity, Trigger,
};
use dx_acpi::MadtEntry;
use dx_base::mem::addr::{PhysAddr, PhysRange};
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::{event_timer, interrupt_controller};
use dx_acpi::Acpi;
use crate::device::Device;
use dx_kcore::runtime::interrupts::IrqSpec;
use dx_base::util::mmio::Mmio;
use dx_arch::arch::mmu;
use dx_arch::sync::{IrqSpinLock, StaticCell};
use dx_arch::arch::port::outb;
use dx_arch::arch::{cpu, percpu};
use dx_base::util::irq::{CpuId, MAX_CPUS};
use core::sync::atomic::{AtomicU64, Ordering};
use dx_arch::arch::smp::CpuStart;
use dx_kcore::runtime::smp::{CpuStarter, SmpError};
use dx_kcore::runtime::{smp, timer};

const MAX_IOAPICS: usize = 8;
const GSI_COUNT: u32 = 256;
const SOFTWARE_IRQ_BASE: u32 = GSI_COUNT;
const SOFTWARE_IRQ_COUNT: u32 = 16;
/// Local APIC interrupt lines, not I/O APIC pins.
const LOCAL_IRQ_BASE: u32 = SOFTWARE_IRQ_BASE + SOFTWARE_IRQ_COUNT;
const LOCAL_IRQ_COUNT: u32 = 1;
/// Message-signalled interrupts: a number and a vector each, no I/O APIC pin.
const MESSAGE_IRQ_BASE: u32 = LOCAL_IRQ_BASE + LOCAL_IRQ_COUNT;
const MESSAGE_IRQ_COUNT: u32 = 64;
const IRQ_COUNT: u32 = MESSAGE_IRQ_BASE + MESSAGE_IRQ_COUNT;
/// Where a message is written to reach a local APIC.
const MESSAGE_ADDRESS: u64 = 0xFEE0_0000;

/// The local APIC timer's interrupt, for the timer service.
pub const LOCAL_TIMER_IRQ: Irq = Irq(LOCAL_IRQ_BASE);
/// The vector the local APIC timer is programmed to raise.
const LOCAL_TIMER_VECTOR: u8 = 0xF0;

const FIRST_DYNAMIC_VECTOR: u8 = 0x30;
const LAST_DYNAMIC_VECTOR: u8 = 0xDF;
const FIRST_SOFTWARE_VECTOR: u8 = 0xE0;
const SPURIOUS_VECTOR: u8 = 0xFF;
const NO_IRQ: u16 = u16::MAX;

const MSR_APIC_BASE: u32 = 0x1B;
const APIC_BASE_X2APIC: u64 = 1 << 10;
const APIC_BASE_ENABLE: u64 = 1 << 11;

// Local APIC register offsets; x2APIC MSRs use `0x800 + offset / 16`.
const LAPIC_ID: usize = 0x20;
const LAPIC_TPR: usize = 0x80;
const LAPIC_EOI: usize = 0xB0;
const LAPIC_SVR: usize = 0xF0;
const LAPIC_ICR_LOW: usize = 0x300;
const LAPIC_ICR_HIGH: usize = 0x310;
const LAPIC_LVT_TIMER: usize = 0x320;
const LAPIC_TIMER_INITIAL: usize = 0x380;
const LAPIC_TIMER_CURRENT: usize = 0x390;
const LAPIC_TIMER_DIVIDE: usize = 0x3E0;
const LVT_MASKED: u32 = 1 << 16;
/// Divide-by-16 configuration; LVT timer mode bits select one-shot mode.
const TIMER_DIVIDE_BY_16: u32 = 0b0011;
const LAPIC_SVR_ENABLE: u32 = 1 << 8;
const MSR_X2APIC_SELF_IPI: u32 = 0x83F;
const MSR_X2APIC_ICR: u32 = 0x830;
/// ICR bits: fixed delivery, physical destination, level asserted.
const ICR_FIXED_ASSERT: u32 = 1 << 14;
const ICR_INIT: u32 = 0b101 << 8;
const ICR_STARTUP: u32 = 0b110 << 8;
const ICR_LEVEL_TRIGGERED: u32 = 1 << 15;
const ICR_LEVEL_ASSERT: u32 = 1 << 14;
const ICR_SHORTHAND_ALL_OTHERS: u32 = 0b11 << 18;
const ICR_DELIVERY_PENDING: u32 = 1 << 12;

// I/O APIC registers and redirection entry bits.
const IOREGSEL: usize = 0x00;
const IOWIN: usize = 0x10;
const IOAPIC_VER: u32 = 1;
const IOAPIC_REDIR_BASE: u32 = 0x10;
const REDIR_POLARITY_LOW: u32 = 1 << 13;
const REDIR_TRIGGER_LEVEL: u32 = 1 << 15;
const REDIR_MASKED: u32 = 1 << 16;

static APIC: StaticCell<Apic> = StaticCell::uninit();

/// The local APIC, in whichever mode firmware left it.
#[derive(Clone, Copy)]
enum Lapic {
    Xapic(Mmio),
    X2apic,
}

impl Lapic {
    fn read(self, reg: usize) -> u32 {
        match self {
            Lapic::Xapic(mmio) => mmio.read32(reg),
            // SAFETY: an architectural APIC register, on a CPU with a local APIC.
            Lapic::X2apic => unsafe { msr::read(0x800 + (reg >> 4) as u32) as u32 },
        }
    }

    fn write(self, reg: usize, value: u32) {
        match self {
            Lapic::Xapic(mmio) => mmio.write32(reg, value),
            // SAFETY: an architectural APIC register, on a CPU with a local APIC.
            Lapic::X2apic => unsafe { msr::write(0x800 + (reg >> 4) as u32, value as u64) },
        }
    }

    fn id(self) -> u32 {
        match self {
            Lapic::Xapic(_) => self.read(LAPIC_ID) >> 24,
            Lapic::X2apic => self.read(LAPIC_ID),
        }
    }

    fn eoi(self) {
        self.write(LAPIC_EOI, 0);
    }

    fn self_ipi(self, vector: u8) {
        match self {
            // SAFETY: an architectural APIC register, on a CPU with a local APIC.
            Lapic::X2apic => unsafe { msr::write(MSR_X2APIC_SELF_IPI, vector as u64) },
            Lapic::Xapic(_) => {
                // Fixed delivery to this core.
                self.write(LAPIC_ICR_LOW, vector as u32 | (1 << 14) | (0b01 << 18));
                // Wait for delivery to complete.
                while self.read(LAPIC_ICR_LOW) & (1 << 12) != 0 {
                    core::hint::spin_loop();
                }
            }
        }
    }
}

/// Where [`Lapic::send_ipi`] delivers.
#[derive(Clone, Copy)]
enum IpiDestination {
    Apic(u32),
    AllOthers,
}

impl Lapic {
    /// Sends a IPI
    fn send_ipi(self, destination: IpiDestination, vector: u8) {
        self.send_command(destination, vector as u32 | ICR_FIXED_ASSERT);
    }

    /// Resets core with `apic_id`
    fn send_init(self, apic_id: u32) {
        self.send_command(IpiDestination::Apic(apic_id), ICR_INIT | ICR_LEVEL_TRIGGERED | ICR_LEVEL_ASSERT);
        if matches!(self, Lapic::Xapic(_)) {
            // in xAPIC cores, the level must be released again
            self.send_command(IpiDestination::Apic(apic_id), ICR_INIT | ICR_LEVEL_TRIGGERED);
        }
    }

    /// Tells core with `apic_id` to start running at `page << 12` (16 bit)
    fn send_startup(self, apic_id: u32, page: u8) {
        self.send_command(IpiDestination::Apic(apic_id), ICR_STARTUP | page as u32);
    }

    /// Writes sn interrupt command
    fn send_command(self, destination: IpiDestination, command: u32) {
        let (apic_id, shorthand) = match destination {
            IpiDestination::Apic(id) => (id, 0),
            IpiDestination::AllOthers => (0, ICR_SHORTHAND_ALL_OTHERS),
        };

        let low = command | shorthand;
        match self {
            // One 64-bit write sends it.
            // SAFETY: an architectural APIC register, on a CPU with a local APIC.
            Lapic::X2apic => unsafe { msr::write(MSR_X2APIC_ICR, (apic_id as u64) << 32 | low as u64) },
            Lapic::Xapic(mmio) => {
                // The destination and command halves must not be split by
                // an interrupt handler that sends an IPI of its own.
                let irq_state = cpu::irq_save();
                mmio.write32(LAPIC_ICR_HIGH, apic_id << 24);
                mmio.write32(LAPIC_ICR_LOW, low);
                while mmio.read32(LAPIC_ICR_LOW) & ICR_DELIVERY_PENDING != 0 {
                    core::hint::spin_loop();
                }
                cpu::irq_restore(irq_state);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct IoApic {
    mmio: Mmio,
    gsi_base: u32,
    entries: u32,
}

impl IoApic {
    // Caller holds the APIC lock across the index/data access.
    fn read(&self, reg: u32) -> u32 {
        self.mmio.write32(IOREGSEL, reg);
        self.mmio.read32(IOWIN)
    }

    fn write(&self, reg: u32, value: u32) {
        self.mmio.write32(IOREGSEL, reg);
        self.mmio.write32(IOWIN, value);
    }

    fn covers(&self, gsi: u32) -> bool {
        gsi >= self.gsi_base && gsi < self.gsi_base + self.entries
    }
}

/// Trigger and polarity for one ISA line, including MADT overrides.
#[derive(Clone, Copy)]
struct IsaLine {
    gsi: u32,
    trigger: Trigger,
    polarity: Polarity,
}

struct Dynamic {
    irq_to_vector: [u8; IRQ_COUNT as usize],
    vector_to_irq: [u16; 256],
    next_vector: u8,
    messages: u32,
}

impl Dynamic {
    fn vector_for(&mut self, irq: u32) -> Result<u8, IrqError> {
        let existing = self.irq_to_vector[irq as usize];
        if existing != 0 {
            return Ok(existing);
        }
        if self.next_vector > LAST_DYNAMIC_VECTOR {
            return Err(IrqError::NoFreeVectors);
        }
        let vector = self.next_vector;
        self.next_vector += 1;
        self.irq_to_vector[irq as usize] = vector;
        self.vector_to_irq[vector as usize] = irq as u16;
        Ok(vector)
    }
}

/// Local and I/O APIC controller.
pub struct Apic {
    lapic: Lapic,
    ioapics: [Option<IoApic>; MAX_IOAPICS],
    isa: [IsaLine; 16],
    boot_apic_id: u32,
    /// Each online CPU's APIC ID plus one, indexed by logical CPU number.
    /// Zero while the CPU is offline.
    apic_ids: [AtomicU64; MAX_CPUS],
    /// Vector bookkeeping and serialized I/O APIC access.
    dynamic: IrqSpinLock<Dynamic>,
}

const INIT_SETTLE_MS: u64 = 10;
const STARTUP_SETTLE_US: u64 = 200;

impl CpuStarter for Apic {
    fn start(&self, hw_id: u64, start: CpuStart) -> Result<(), SmpError> {
        let apic_id = u32::try_from(hw_id).map_err(|_| SmpError::InvalidCpu)?;
        let page = u8::try_from(start.entry >> 12).map_err(|_| SmpError::InvalidCpu)?;

        // init-sipi-sipi sequence
        self.lapic.send_init(apic_id);
        timer::delay_ms(INIT_SETTLE_MS);
        for _ in 0..2 {
            self.lapic.send_startup(apic_id, page);
            timer::delay_us(STARTUP_SETTLE_US);
        }
        Ok(())
    }
}

impl Apic {
    fn apic_id_of(&self, cpu: CpuId) -> Result<u32, IrqError> {
        let slot = self.apic_ids.get(cpu.index()).ok_or(IrqError::OutOfRange)?;
        match slot.load(Ordering::Acquire) {
            0 => Err(IrqError::CpuOffline),
            id_plus_one => Ok((id_plus_one - 1) as u32),
        }
    }

    fn ioapic_for(&self, gsi: u32) -> Option<(IoApic, u32)> {
        self.ioapics
            .iter()
            .flatten()
            .find(|io| io.covers(gsi))
            .map(|io| (*io, gsi - io.gsi_base))
    }
}

fn redir_bits(trigger: Trigger, polarity: Polarity) -> u32 {
    let trig = if trigger == Trigger::Level { REDIR_TRIGGER_LEVEL } else { 0 };
    let pol = if polarity == Polarity::ActiveLow { REDIR_POLARITY_LOW } else { 0 };
    trig | pol
}

impl InterruptController for Apic {
    fn irq_count(&self) -> u32 {
        IRQ_COUNT
    }

    fn init_this_cpu(&self) -> Result<(), IrqError> {
        // A core comes out of reset in xAPIC mode. The architecture requires
        // enabling the APIC before switching it to x2APIC, so do it in two steps.
        // SAFETY: an architectural APIC register, on a CPU with a local APIC.
        let base = unsafe { msr::read(MSR_APIC_BASE) } | APIC_BASE_ENABLE;
        // SAFETY: an architectural APIC register, on a CPU with a local APIC.
        unsafe { msr::write(MSR_APIC_BASE, base) };
        if matches!(self.lapic, Lapic::X2apic) {
            // SAFETY: an architectural APIC register, on a CPU with a local APIC.
            unsafe { msr::write(MSR_APIC_BASE, base | APIC_BASE_X2APIC) };
        }
        self.lapic.write(LAPIC_TPR, 0);
        self.lapic.write(LAPIC_SVR, LAPIC_SVR_ENABLE | SPURIOUS_VECTOR as u32);

        // Record how to reach this core
        let cpu = percpu::current().map_or(0, |header| header.id());
        let slot = self.apic_ids.get(cpu).ok_or(IrqError::OutOfRange)?;
        slot.store(self.lapic.id() as u64 + 1, Ordering::Release);
        Ok(())
    }

    fn enable(&self, irq: Irq) -> Result<(), IrqError> {
        if irq.0 >= SOFTWARE_IRQ_BASE {
            // Software interrupts cannot be masked here.
            return if irq.0 < IRQ_COUNT { Ok(()) } else { Err(IrqError::OutOfRange) };
        }
        let (io, pin) = self.ioapic_for(irq.0).ok_or(IrqError::OutOfRange)?;
        let mut dynamic = self.dynamic.lock();
        let vector = dynamic.vector_for(irq.0)?;

        let reg = IOAPIC_REDIR_BASE + 2 * pin;
        let keep = io.read(reg) & (REDIR_POLARITY_LOW | REDIR_TRIGGER_LEVEL);
        // Route fixed-delivery interrupts to the boot core.
        io.write(reg + 1, self.boot_apic_id << 24);
        io.write(reg, keep | vector as u32);
        Ok(())
    }

    fn disable(&self, irq: Irq) -> Result<(), IrqError> {
        // Masked at the device, not here.
        if (MESSAGE_IRQ_BASE..IRQ_COUNT).contains(&irq.0) {
            return Ok(());
        }
        if irq.0 >= SOFTWARE_IRQ_BASE {
            return Err(IrqError::Unsupported);
        }
        let (io, pin) = self.ioapic_for(irq.0).ok_or(IrqError::OutOfRange)?;
        let _dynamic = self.dynamic.lock();
        let reg = IOAPIC_REDIR_BASE + 2 * pin;
        io.write(reg, io.read(reg) | REDIR_MASKED);
        Ok(())
    }

    fn configure(&self, irq: Irq, trigger: Trigger, polarity: Polarity) -> Result<(), IrqError> {
        // A message is an edge by nature.
        if (MESSAGE_IRQ_BASE..IRQ_COUNT).contains(&irq.0) && trigger == Trigger::Edge {
            return Ok(());
        }
        if irq.0 >= SOFTWARE_IRQ_BASE {
            return Err(IrqError::Unsupported);
        }
        let (io, pin) = self.ioapic_for(irq.0).ok_or(IrqError::OutOfRange)?;
        let _dynamic = self.dynamic.lock();
        let reg = IOAPIC_REDIR_BASE + 2 * pin;
        let lo = io.read(reg) & !(REDIR_POLARITY_LOW | REDIR_TRIGGER_LEVEL);
        io.write(reg, lo | redir_bits(trigger, polarity));
        Ok(())
    }

    fn acknowledge(&self, cpu_vector: Option<u32>) -> Option<Claim> {
        let vector = cpu_vector? as u8;
        if vector == SPURIOUS_VECTOR {
            // Spurious interrupts must not be EOI'd.
            return None;
        }
        let irq = if vector == LOCAL_TIMER_VECTOR {
            LOCAL_TIMER_IRQ.0
        } else if vector >= FIRST_SOFTWARE_VECTOR && vector < FIRST_SOFTWARE_VECTOR + SOFTWARE_IRQ_COUNT as u8 {
            SOFTWARE_IRQ_BASE + (vector - FIRST_SOFTWARE_VECTOR) as u32
        } else {
            // An unassigned vector comes out as `NO_IRQ`, so it still gets an EOI.
            self.dynamic.lock().vector_to_irq[vector as usize] as u32
        };
        Some(Claim { irq: Irq(irq), raw: vector as u32 })
    }

    fn end_of_interrupt(&self, _claim: Claim) {
        // LAPIC EOI also reaches the I/O APIC for level-triggered lines.
        self.lapic.eoi();
    }

    fn software_irq(&self, n: u8) -> Option<Irq> {
        ((n as u32) < SOFTWARE_IRQ_COUNT).then(|| Irq(SOFTWARE_IRQ_BASE + n as u32))
    }

    fn allocate_message(&self) -> Result<MessageIrq, IrqError> {
        let mut dynamic = self.dynamic.lock();
        if dynamic.messages >= MESSAGE_IRQ_COUNT {
            return Err(IrqError::NoFreeVectors);
        }
        let irq = MESSAGE_IRQ_BASE + dynamic.messages;
        let vector = dynamic.vector_for(irq)?;
        dynamic.messages += 1;
        // Physical destination, fixed delivery, to the boot core.
        Ok(MessageIrq {
            irq: Irq(irq),
            trigger: Trigger::Edge,
            polarity: Polarity::ActiveHigh,
            address: MESSAGE_ADDRESS | u64::from(self.boot_apic_id & 0xFF) << 12,
            data: u32::from(vector),
        })
    }

    fn isa_irq(&self, line: u8) -> Option<IrqSpec> {
        let isa = self.isa.get(line as usize)?;
        Some(IrqSpec { irq: Irq(isa.gsi), trigger: isa.trigger, polarity: isa.polarity })
    }

    fn raise_self(&self, irq: Irq) -> Result<(), IrqError> {
        if irq.0 < SOFTWARE_IRQ_BASE || irq.0 >= LOCAL_IRQ_BASE {
            return Err(IrqError::Unsupported);
        }
        self.lapic.self_ipi(FIRST_SOFTWARE_VECTOR + (irq.0 - SOFTWARE_IRQ_BASE) as u8);
        Ok(())
    }

    fn raise_on(&self, irq: Irq, target: IpiTarget) -> Result<(), IrqError> {
        if irq.0 < SOFTWARE_IRQ_BASE || irq.0 >= LOCAL_IRQ_BASE {
            return Err(IrqError::Unsupported);
        }
        let destination = match target {
            IpiTarget::Cpu(cpu) => IpiDestination::Apic(self.apic_id_of(cpu)?),
            IpiTarget::AllOthers => IpiDestination::AllOthers,
        };
        self.lapic.send_ipi(destination, FIRST_SOFTWARE_VECTOR + (irq.0 - SOFTWARE_IRQ_BASE) as u8);
        Ok(())
    }
}

/// Starts a one-shot countdown; `masked` suppresses its interrupt for calibration.
pub fn lapic_timer_program(initial: u32, masked: bool) {
    let Some(apic) = APIC.get() else { return };
    let lapic = apic.lapic;
    lapic.write(LAPIC_TIMER_DIVIDE, TIMER_DIVIDE_BY_16);
    lapic.write(LAPIC_LVT_TIMER, LOCAL_TIMER_VECTOR as u32 | if masked { LVT_MASKED } else { 0 });
    lapic.write(LAPIC_TIMER_INITIAL, initial);
}

/// Stops the countdown and masks the timer's interrupt.
pub fn lapic_timer_stop() {
    let Some(apic) = APIC.get() else { return };
    let lapic = apic.lapic;
    lapic.write(LAPIC_LVT_TIMER, LVT_MASKED | LOCAL_TIMER_VECTOR as u32);
    lapic.write(LAPIC_TIMER_INITIAL, 0);
}

/// Returns the ticks left in the countdown.
pub fn lapic_timer_remaining() -> u32 {
    APIC.get().map_or(0, |apic| apic.lapic.read(LAPIC_TIMER_CURRENT))
}

/// Remaps and masks the legacy 8259 PICs.
fn disable_legacy_pic() {
    // SAFETY: standard 8259 initialisation sequence on the PC's fixed ports.
    unsafe {
        let wait = || outb(0x80, 0);
        outb(0x20, 0x11);
        wait();
        outb(0xA0, 0x11);
        wait();
        outb(0x21, 0x20);
        wait();
        outb(0xA1, 0x28);
        wait();
        outb(0x21, 0x04);
        wait();
        outb(0xA1, 0x02);
        wait();
        outb(0x21, 0x01);
        wait();
        outb(0xA1, 0x01);
        wait();
        outb(0x21, 0xFF);
        outb(0xA1, 0xFF);
    }
}

fn cpu_has_apic() -> bool {
    // SAFETY: CPUID leaf 1 exists on every x86_64 CPU.
    let leaf = core::arch::x86_64::__cpuid(1);
    leaf.edx & (1 << 9) != 0
}

/// Initializes the APICs from the MADT and masks every I/O APIC pin.
fn init(dev: &Device) -> Result<&'static dyn InterruptController, IrqError> {
    if !cpu_has_apic() {
        return Err(IrqError::NoController);
    }
    let acpi = Acpi::get().ok_or(IrqError::NoController)?;
    let madt = acpi.madt().map_err(|_| IrqError::NoController)?;

    let mut io_found = [None::<(u32, u32)>; MAX_IOAPICS]; // (address, gsi base)
    let mut io_count = 0;
    let mut isa = core::array::from_fn::<IsaLine, 16, _>(|line| IsaLine {
        gsi: line as u32,
        trigger: Trigger::Edge,
        polarity: Polarity::ActiveHigh,
    });

    for entry in madt.entries() {
        match entry {
            MadtEntry::IoApic { address, gsi_base, .. } if io_count < MAX_IOAPICS => {
                io_found[io_count] = Some((address, gsi_base));
                io_count += 1;
            }
            MadtEntry::InterruptOverride { bus: 0, source_irq, gsi, flags } if (source_irq as usize) < 16 => {
                isa[source_irq as usize] = IsaLine {
                    gsi,
                    // 0b00 means "conforms to the bus": ISA is edge, active high.
                    polarity: if flags & 0b11 == 0b11 { Polarity::ActiveLow } else { Polarity::ActiveHigh },
                    trigger: if (flags >> 2) & 0b11 == 0b11 { Trigger::Level } else { Trigger::Edge },
                };
            }
            _ => {}
        }
    }
    if io_count == 0 {
        return Err(IrqError::NoController);
    }

    disable_legacy_pic();

    // Use the local APIC mode configured by firmware.
    // SAFETY: an architectural APIC register, on a CPU with a local APIC.
    let base_msr = unsafe { msr::read(MSR_APIC_BASE) };
    let lapic = if base_msr & APIC_BASE_X2APIC != 0 {
        Lapic::X2apic
    } else {
        let base = (base_msr & 0xFFFF_F000) as usize;
        let registers = mmu::map_device(PhysRange::new(PhysAddr::new(base), 0x1000))
            .map_err(|_| IrqError::InitFailed)?;
        // SAFETY: just mapped as device memory.
        Lapic::Xapic(unsafe { Mmio::new(registers.as_usize()) })
    };

    let mut ioapics = [None::<IoApic>; MAX_IOAPICS];
    for (slot, found) in ioapics.iter_mut().zip(io_found.iter()) {
        let Some((address, gsi_base)) = *found else { continue };
        // Map the I/O APIC window listed by the device.
        let mmio = dev.mem_at(address as usize).map_err(|_| IrqError::InitFailed)?.mmio();
        let mut io = IoApic { mmio, gsi_base, entries: 0 };
        io.entries = ((io.read(IOAPIC_VER) >> 16) & 0xFF) + 1;

        // Mask every pin; preserve ISA overrides and use PCI defaults elsewhere.
        for pin in 0..io.entries {
            let gsi = gsi_base + pin;
            let (trigger, polarity) = isa
                .iter()
                .find(|line| line.gsi == gsi)
                .map(|line| (line.trigger, line.polarity))
                .unwrap_or((Trigger::Level, Polarity::ActiveLow));
            io.write(IOAPIC_REDIR_BASE + 2 * pin, REDIR_MASKED | redir_bits(trigger, polarity));
            io.write(IOAPIC_REDIR_BASE + 2 * pin + 1, 0);
        }
        *slot = Some(io);
    }

    let boot_apic_id = lapic.id();
    let apic = APIC.get_or_init(|| Apic {
        lapic,
        ioapics,
        isa,
        boot_apic_id,
        apic_ids: [const { AtomicU64::new(0) }; MAX_CPUS],
        dynamic: IrqSpinLock::new(Dynamic {
            irq_to_vector: [0; IRQ_COUNT as usize],
            vector_to_irq: [NO_IRQ; 256],
            next_vector: FIRST_DYNAMIC_VECTOR,
            messages: 0,
        }),
    });
    
    smp::offer_starter(apic);
    Ok(apic)
}

/// Registers the APIC interrupt controller and local APIC timer.
fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let controller = init(dev).map_err(|error| match error {
        IrqError::NoController => ProbeError::NotPresent,
        _ => ProbeError::InitFailed,
    })?;

    interrupt_controller::register_static(dev, controller);
    event_timer::register(dev, super::lapic_timer::LapicTimer);
    Ok(())
}

driver! {
    name: "x64-apic",
    matches: [Match::AcpiTable("APIC")],
    probe: probe,
}
