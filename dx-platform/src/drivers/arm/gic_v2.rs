//! ARM Generic Interrupt Controller v2 (GIC-400, Cortex-A15/A7).
//! IDs 0–15 are SGIs, 16–31 PPIs, and 32+ SPIs.

use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::interrupt_controller::{
    self, Claim, CpuId, InterruptController, IpiTarget, Irq, IrqError, IrqSpec, Polarity, Trigger,
};
use crate::device::Device;
use dx_base::util::mmio::Mmio;
use dx_arch::arch::percpu;
use dx_arch::sync::IrqSpinLock;
use dx_base::util::irq::MAX_CPUS;
use core::sync::atomic::{AtomicU8, Ordering};

// Distributor registers
const GICD_CTLR: usize = 0x000;
const GICD_TYPER: usize = 0x004;
const GICD_ISENABLER: usize = 0x100;
const GICD_ICENABLER: usize = 0x180;
const GICD_IPRIORITYR: usize = 0x400;
const GICD_ITARGETSR: usize = 0x800;
const GICD_ICFGR: usize = 0xC00;
const GICD_SGIR: usize = 0xF00;

// CPU interface registers
const GICC_CTLR: usize = 0x00;
const GICC_PMR: usize = 0x04;
const GICC_BPR: usize = 0x08;
const GICC_IAR: usize = 0x0C;
const GICC_EOIR: usize = 0x10;

/// Interrupt ids at and above this are special (spurious).
const FIRST_SPECIAL_ID: u32 = 1020;
const SGI_COUNT: u32 = 16;
const FIRST_SPI: u32 = 32;
/// Default interrupt priority, below the PMR threshold.
const DEFAULT_PRIORITY: u32 = 0xA0;
const PRIORITY_MASK: u32 = 0xF0;

/// A GICv2: one distributor, plus a banked per-core CPU interface.
pub struct GicV2 {
    distributor: Mmio,
    cpu_interface: Mmio,
    irq_count: u32,
    /// Serializes read-modify-write access to configuration and target registers.
    rmw: IrqSpinLock<()>,
    /// Each online CPU's CPU-interface bit, as the target registers and
    /// `GICD_SGIR` name it, indexed by logical CPU number. Zero while offline.
    cpu_targets: [AtomicU8; MAX_CPUS],
}

/// cores a software-generated interrupt goes to (`GICD_SGIR` bits 25:24).
#[derive(Clone, Copy)]
enum SgiFilter {
    /// The CPU-interface bits in the list.
    List(u8),
    AllOthers,
    SelfOnly,
}

impl GicV2 {
    /// The CPU-interface bit of an online CPU.
    fn target_mask(&self, cpu: CpuId) -> Result<u8, IrqError> {
        let slot = self.cpu_targets.get(cpu.index()).ok_or(IrqError::OutOfRange)?;
        match slot.load(Ordering::Acquire) {
            0 => Err(IrqError::CpuOffline),
            mask => Ok(mask),
        }
    }

    fn send_sgi(&self, irq: Irq, filter: SgiFilter) -> Result<(), IrqError> {
        if irq.0 >= SGI_COUNT {
            return Err(IrqError::Unsupported);
        }
        let (filter, list) = match filter {
            SgiFilter::List(mask) => (0b00, mask),
            SgiFilter::AllOthers => (0b01, 0),
            SgiFilter::SelfOnly => (0b10, 0),
        };
        self.distributor.write32(GICD_SGIR, filter << 24 | (list as u32) << 16 | irq.0);
        Ok(())
    }

    fn check(&self, irq: Irq) -> Result<u32, IrqError> {
        if irq.0 >= self.irq_count {
            Err(IrqError::OutOfRange)
        } else {
            Ok(irq.0)
        }
    }

    /// Initializes the distributor with interrupts masked and routed to this core.
    fn init_distributor(&self) {
        let d = self.distributor;
        d.write32(GICD_CTLR, 0);

        // Route SPIs to this core; initialize them level-triggered and disabled.
        let target = d.read32(GICD_ITARGETSR) & 0xFF;
        let target_word = target * 0x0101_0101;
        let mut id = FIRST_SPI;
        while id < self.irq_count {
            d.write32(GICD_IPRIORITYR + id as usize, DEFAULT_PRIORITY * 0x0101_0101);
            d.write32(GICD_ITARGETSR + id as usize, target_word);
            id += 4;
        }
        let mut id = FIRST_SPI;
        while id < self.irq_count {
            d.write32(GICD_ICFGR + id as usize / 4, 0);
            id += 16;
        }
        let mut id = FIRST_SPI;
        while id < self.irq_count {
            d.write32(GICD_ICENABLER + (id as usize / 32) * 4, u32::MAX);
            id += 32;
        }

        d.write32(GICD_CTLR, 1);
    }
}

impl InterruptController for GicV2 {
    fn irq_count(&self) -> u32 {
        self.irq_count
    }

    fn init_this_cpu(&self) -> Result<(), IrqError> {
        let d = self.distributor;
        // The SGI/PPI target registers read back this core's own interface
        // bit. Secondary cores have installed their per-CPU header by now;
        // the boot core may not have, and is CPU 0.
        let cpu = percpu::current().map_or(0, |header| header.id());
        let slot = self.cpu_targets.get(cpu).ok_or(IrqError::OutOfRange)?;
        slot.store(d.read32(GICD_ITARGETSR) as u8, Ordering::Release);

        // SGI/PPI registers are banked per core.
        d.write32(GICD_ICENABLER, u32::MAX);
        for word in 0..(FIRST_SPI as usize / 4) {
            d.write32(GICD_IPRIORITYR + word * 4, DEFAULT_PRIORITY * 0x0101_0101);
        }

        let c = self.cpu_interface;
        c.write32(GICC_PMR, PRIORITY_MASK);
        c.write32(GICC_BPR, 0);
        c.write32(GICC_CTLR, 1);
        Ok(())
    }

    fn enable(&self, irq: Irq) -> Result<(), IrqError> {
        let id = self.check(irq)?;
        // Write-one-to-set; no read-modify-write is needed.
        self.distributor.write32(GICD_ISENABLER + (id as usize / 32) * 4, 1 << (id % 32));
        Ok(())
    }

    fn disable(&self, irq: Irq) -> Result<(), IrqError> {
        let id = self.check(irq)?;
        self.distributor.write32(GICD_ICENABLER + (id as usize / 32) * 4, 1 << (id % 32));
        Ok(())
    }

    fn configure(&self, irq: Irq, trigger: Trigger, polarity: Polarity) -> Result<(), IrqError> {
        let id = self.check(irq)?;
        // SGIs are fixed edge-triggered; the GIC supports active-high only.
        if id < SGI_COUNT || polarity == Polarity::ActiveLow {
            return Err(IrqError::Unsupported);
        }

        let _guard = self.rmw.lock();
        let reg = GICD_ICFGR + (id as usize / 16) * 4;
        let shift = (id % 16) * 2;
        let mut value = self.distributor.read32(reg) & !(0b11 << shift);
        if trigger == Trigger::Edge {
            value |= 0b10 << shift;
        }
        self.distributor.write32(reg, value);
        Ok(())
    }

    /// Decodes `<type number flags>` cells. Type 0 is an SPI, type 1 a PPI;
    /// the low four flag bits specify polarity and trigger mode.
    fn translate(&self, cells: &[u32]) -> Result<IrqSpec, IrqError> {
        let &[kind, number, flags] = cells else {
            return Err(IrqError::Unsupported);
        };
        let id = match kind {
            0 => number.checked_add(FIRST_SPI),
            1 => number.checked_add(SGI_COUNT),
            _ => None,
        }
            .ok_or(IrqError::Unsupported)?;
        let irq = Irq(id);
        self.check(irq)?;

        let (trigger, polarity) = match flags & 0xF {
            0b0001 => (Trigger::Edge, Polarity::ActiveHigh),
            0b0010 => (Trigger::Edge, Polarity::ActiveLow),
            0b0100 => (Trigger::Level, Polarity::ActiveHigh),
            0b1000 => (Trigger::Level, Polarity::ActiveLow),
            _ => return Err(IrqError::Unsupported),
        };
        Ok(IrqSpec { irq, trigger, polarity })
    }

    fn set_affinity(&self, irq: Irq, cpu: CpuId) -> Result<(), IrqError> {
        let id = self.check(irq)?;
        // Only SPIs are routable.
        if id < FIRST_SPI {
            return Err(IrqError::Unsupported);
        }
        let target = self.target_mask(cpu)?;

        let _guard = self.rmw.lock();
        let reg = GICD_ITARGETSR + (id as usize & !3);
        let shift = (id & 3) * 8;
        let value = self.distributor.read32(reg) & !(0xFF << shift) | (target as u32) << shift;
        self.distributor.write32(reg, value);
        Ok(())
    }

    fn acknowledge(&self, _cpu_vector: Option<u32>) -> Option<Claim> {
        let iar = self.cpu_interface.read32(GICC_IAR);
        let id = iar & 0x3FF;
        // IDs 1022 and 1023 are spurious and must not be EOI'd.
        (id < FIRST_SPECIAL_ID).then_some(Claim { irq: Irq(id), raw: iar })
    }

    fn end_of_interrupt(&self, claim: Claim) {
        // Preserve the IAR value; SGIs encode the sending core in it.
        self.cpu_interface.write32(GICC_EOIR, claim.raw);
    }

    fn software_irq(&self, n: u8) -> Option<Irq> {
        ((n as u32) < SGI_COUNT).then_some(Irq(n as u32))
    }

    fn raise_self(&self, irq: Irq) -> Result<(), IrqError> {
        self.send_sgi(irq, SgiFilter::SelfOnly)
    }

    fn raise_on(&self, irq: Irq, target: IpiTarget) -> Result<(), IrqError> {
        let filter = match target {
            IpiTarget::Cpu(cpu) => SgiFilter::List(self.target_mask(cpu)?),
            IpiTarget::AllOthers => SgiFilter::AllOthers,
        };
        self.send_sgi(irq, filter)
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    // `reg` lists the distributor, then the CPU interface.
    let distributor = dev.mem(0)?.mmio();
    let cpu_interface = dev.mem(1)?.mmio();

    let typer = distributor.read32(GICD_TYPER);
    let irq_count = (((typer & 0x1F) + 1) * 32).min(FIRST_SPECIAL_ID);

    let gic = GicV2 {
        distributor,
        cpu_interface,
        irq_count,
        rmw: IrqSpinLock::new(()),
        cpu_targets: [const { AtomicU8::new(0) }; MAX_CPUS],
    };
    gic.init_distributor();
    interrupt_controller::register(dev, gic);
    Ok(())
}

driver! {
    name: "gic-v2",
    matches: [
        Match::Fdt("arm,cortex-a15-gic"),
        Match::Fdt("arm,cortex-a7-gic"),
        Match::Fdt("arm,gic-400"),
    ],
    probe: probe,
}
