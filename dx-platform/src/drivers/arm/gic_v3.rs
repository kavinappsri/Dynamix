//! ARM Generic Interrupt Controller v3 and v4.
//!
//! One distributor routes the shared interrupts (SPIs, 32 and up) by CPU
//! affinity. Each core has a redistributor for its private interrupts (SGIs
//! 0–15, PPIs 16–31), and a CPU interface in system registers.
//!
//! GICv4 adds direct injection of virtual interrupts, which only a hypervisor
//! can use. Here it differs from v3 only in the size of a redistributor.
//!
//! TODO: LPIs and the ITS (needed for MSI), extended SPI and PPI ranges.

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use super::gic::{self, DEFAULT_PRIORITY, FIRST_SPECIAL_ID, FIRST_SPI, PRIORITY_MASK, SGI_COUNT};
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::interrupt_controller::{
    self, Claim, CpuId, InterruptController, IpiTarget, Irq, IrqError, IrqSpec, Polarity, Trigger,
};
use crate::device::Device;
use dx_base::util::irq::MAX_CPUS;
use dx_base::util::mmio::Mmio;
use dx_arch::arch::{gic as cpu_interface, percpu, smp};
use dx_arch::sync::IrqSpinLock;

// Distributor registers
const GICD_CTLR: usize = 0x0000;
const GICD_TYPER: usize = 0x0004;
const GICD_IROUTER: usize = 0x6000;
const GICD_CTLR_ENABLE_GRP1: u32 = 1 << 0;
const GICD_CTLR_ENABLE_GRP1A: u32 = 1 << 1;
const GICD_CTLR_ARE: u32 = 1 << 4;
const GICD_CTLR_RWP: u32 = 1 << 31;

// Registers with the same offset in the distributor (SPIs) and in a
// redistributor's SGI frame (SGIs and PPIs)
const IGROUPR: usize = 0x0080;
const ISENABLER: usize = 0x0100;
const ICENABLER: usize = 0x0180;
const ICACTIVER: usize = 0x0380;
const IPRIORITYR: usize = 0x0400;
const ICFGR: usize = 0x0C00;

// Redistributor registers
const GICR_CTLR: usize = 0x0000;
const GICR_TYPER: usize = 0x0008;
const GICR_WAKER: usize = 0x0014;
const GICR_CTLR_RWP: u32 = 1 << 3;
const GICR_TYPER_VLPIS: u32 = 1 << 1;
const GICR_TYPER_LAST: u32 = 1 << 4;
const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

/// The second 64 KiB frame of a redistributor.
const SGI_FRAME: usize = 0x1_0000;
/// Size of a GICv3 redistributor, and of a GICv4 one.
const REDISTRIBUTOR_SIZE: usize = 0x2_0000;
const REDISTRIBUTOR_SIZE_V4: usize = 0x4_0000;

const MAX_REDISTRIBUTOR_REGIONS: usize = 4;
/// Register polls before giving up on the hardware.
const POLL_LIMIT: u32 = 1_000_000;

/// A run of consecutive redistributors.
#[derive(Clone, Copy)]
struct Region {
    base: Mmio,
    len: usize,
}

/// What is known about an online CPU.
struct Core {
    /// Its redistributor, as an offset into `regions[region]`.
    offset: AtomicUsize,
    region: AtomicUsize,
    /// `Aff3.Aff2.Aff1.Aff0`.
    affinity: AtomicU32,
    /// Set last, once the fields above are valid.
    online: AtomicU32,
}

pub struct GicV3 {
    distributor: Mmio,
    regions: [Option<Region>; MAX_REDISTRIBUTOR_REGIONS],
    /// Distance between redistributors, if the device tree overrides it.
    stride: Option<usize>,
    irq_count: u32,
    /// Serializes read-modify-write access to the configuration registers.
    rmw: IrqSpinLock<()>,
    cores: [Core; MAX_CPUS],
}

/// Packs an MPIDR-style affinity into the 32 bits `GICR_TYPER` reports.
fn packed_affinity(hw_id: u64) -> u32 {
    ((hw_id >> 8) as u32 & 0xFF00_0000) | (hw_id as u32 & 0x00FF_FFFF)
}

/// The inverse, in the layout of `GICD_IROUTER`.
fn route(affinity: u32) -> u64 {
    (u64::from(affinity & 0xFF00_0000) << 8) | u64::from(affinity & 0x00FF_FFFF)
}

/// The `ICC_SGI1R` value that sends `sgi` to the core with `affinity`.
fn sgi_to(sgi: u32, affinity: u32) -> u64 {
    let [aff0, aff1, aff2, aff3] = affinity.to_le_bytes().map(u64::from);
    let target = 1 << (aff0 % 16);
    // Affinity level 0 is addressed sixteen cores at a time.
    let range = aff0 / 16;
    target | aff1 << 16 | u64::from(sgi) << 24 | aff2 << 32 | range << 44 | aff3 << 48
}

/// `ICC_SGI1R` routing mode: every core but the sender.
const SGI_ALL_OTHERS: u64 = 1 << 40;

fn write_route(distributor: Mmio, id: u32, affinity: u32) {
    let offset = GICD_IROUTER + id as usize * 8;
    let value = route(affinity);
    distributor.write32(offset, value as u32);
    distributor.write32(offset + 4, (value >> 32) as u32);
}

/// Polls until `done`, giving up after [`POLL_LIMIT`] tries.
fn wait_for(mut done: impl FnMut() -> bool) -> Result<(), IrqError> {
    for _ in 0..POLL_LIMIT {
        if done() {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(IrqError::Unsupported)
}

impl GicV3 {
    fn check(&self, irq: Irq) -> Result<u32, IrqError> {
        if irq.0 >= self.irq_count {
            Err(IrqError::OutOfRange)
        } else {
            Ok(irq.0)
        }
    }

    fn this_cpu() -> usize {
        // The boot core may not have installed its per-CPU header yet, and is CPU 0.
        percpu::current().map_or(0, |header| header.id())
    }

    /// The affinity and redistributor of an online CPU.
    fn core(&self, cpu: usize) -> Result<(u32, Mmio), IrqError> {
        let core = self.cores.get(cpu).ok_or(IrqError::OutOfRange)?;
        if core.online.load(Ordering::Acquire) == 0 {
            return Err(IrqError::CpuOffline);
        }
        let region = self.regions[core.region.load(Ordering::Relaxed)].ok_or(IrqError::CpuOffline)?;
        let base = region.base.offset(core.offset.load(Ordering::Relaxed));
        Ok((core.affinity.load(Ordering::Relaxed), base))
    }

    /// Finds the redistributor of the core with `affinity`, as a region index
    /// and an offset into it.
    fn find_redistributor(&self, affinity: u32) -> Option<(usize, usize)> {
        for (index, region) in self.regions.iter().enumerate() {
            let Some(region) = region else { continue };
            let mut offset = 0;
            while offset + REDISTRIBUTOR_SIZE <= region.len {
                let typer = region.base.read32(offset + GICR_TYPER);
                if region.base.read32(offset + GICR_TYPER + 4) == affinity {
                    return Some((index, offset));
                }
                if typer & GICR_TYPER_LAST != 0 {
                    break;
                }
                offset += self.stride.unwrap_or(if typer & GICR_TYPER_VLPIS != 0 {
                    REDISTRIBUTOR_SIZE_V4
                } else {
                    REDISTRIBUTOR_SIZE
                });
            }
        }
        None
    }

    /// Waits for distributor writes that disable things to take effect.
    fn wait_distributor(&self) -> Result<(), IrqError> {
        wait_for(|| self.distributor.read32(GICD_CTLR) & GICD_CTLR_RWP == 0)
    }

    /// Initializes the distributor: SPIs in group 1, masked, level-triggered
    /// and routed to this core.
    fn init_distributor(&self) -> Result<(), IrqError> {
        let d = self.distributor;
        d.write32(GICD_CTLR, 0);
        self.wait_distributor()?;
        // Affinity routing may only change while the groups are disabled.
        d.write32(GICD_CTLR, GICD_CTLR_ARE);
        self.wait_distributor()?;

        for id in (FIRST_SPI..self.irq_count).step_by(32) {
            let word = id as usize / 32 * 4;
            d.write32(ICENABLER + word, u32::MAX);
            d.write32(ICACTIVER + word, u32::MAX);
            d.write32(IGROUPR + word, u32::MAX);
        }
        for id in (FIRST_SPI..self.irq_count).step_by(16) {
            d.write32(ICFGR + id as usize / 4, 0);
        }
        for id in (FIRST_SPI..self.irq_count).step_by(4) {
            d.write32(IPRIORITYR + id as usize, DEFAULT_PRIORITY * 0x0101_0101);
        }
        let boot = packed_affinity(smp::hw_id());
        for id in FIRST_SPI..self.irq_count {
            write_route(d, id, boot);
        }
        self.wait_distributor()?;

        d.write32(GICD_CTLR, GICD_CTLR_ARE | GICD_CTLR_ENABLE_GRP1 | GICD_CTLR_ENABLE_GRP1A);
        self.wait_distributor()
    }

    /// Wakes this core's redistributor and resets its private interrupts.
    fn init_redistributor(redistributor: Mmio) -> Result<(), IrqError> {
        let waker = redistributor.read32(GICR_WAKER);
        redistributor.write32(GICR_WAKER, waker & !GICR_WAKER_PROCESSOR_SLEEP);
        wait_for(|| redistributor.read32(GICR_WAKER) & GICR_WAKER_CHILDREN_ASLEEP == 0)?;

        let sgi = redistributor.offset(SGI_FRAME);
        sgi.write32(ICENABLER, u32::MAX);
        sgi.write32(ICACTIVER, u32::MAX);
        sgi.write32(IGROUPR, u32::MAX);
        for word in 0..(FIRST_SPI as usize / 4) {
            sgi.write32(IPRIORITYR + word * 4, DEFAULT_PRIORITY * 0x0101_0101);
        }
        wait_for(|| redistributor.read32(GICR_CTLR) & GICR_CTLR_RWP == 0)
    }

    /// The register frame and word offset that hold `id`'s enable bit.
    fn enable_bit(&self, id: u32) -> Result<(Mmio, usize, u32), IrqError> {
        if id < FIRST_SPI {
            let (_, redistributor) = self.core(Self::this_cpu())?;
            Ok((redistributor.offset(SGI_FRAME), 0, 1 << id))
        } else {
            Ok((self.distributor, id as usize / 32 * 4, 1 << (id % 32)))
        }
    }
}

impl InterruptController for GicV3 {
    fn irq_count(&self) -> u32 {
        self.irq_count
    }

    fn init_this_cpu(&self) -> Result<(), IrqError> {
        let cpu = Self::this_cpu();
        let core = self.cores.get(cpu).ok_or(IrqError::OutOfRange)?;
        let affinity = packed_affinity(smp::hw_id());
        let (region, offset) = self.find_redistributor(affinity).ok_or(IrqError::Unsupported)?;
        let base = self.regions[region].ok_or(IrqError::Unsupported)?.base.offset(offset);

        Self::init_redistributor(base)?;
        if !cpu_interface::enable_system_registers() {
            return Err(IrqError::Unsupported);
        }
        cpu_interface::enable_cpu_interface(PRIORITY_MASK as u8);

        core.region.store(region, Ordering::Relaxed);
        core.offset.store(offset, Ordering::Relaxed);
        core.affinity.store(affinity, Ordering::Relaxed);
        core.online.store(1, Ordering::Release);
        Ok(())
    }

    /// SGIs and PPIs are enabled on the calling core only.
    fn enable(&self, irq: Irq) -> Result<(), IrqError> {
        let (frame, word, bit) = self.enable_bit(self.check(irq)?)?;
        frame.write32(ISENABLER + word, bit);
        Ok(())
    }

    fn disable(&self, irq: Irq) -> Result<(), IrqError> {
        let id = self.check(irq)?;
        let (frame, word, bit) = self.enable_bit(id)?;
        frame.write32(ICENABLER + word, bit);
        if id < FIRST_SPI {
            let (_, redistributor) = self.core(Self::this_cpu())?;
            wait_for(|| redistributor.read32(GICR_CTLR) & GICR_CTLR_RWP == 0)
        } else {
            self.wait_distributor()
        }
    }

    fn configure(&self, irq: Irq, trigger: Trigger, polarity: Polarity) -> Result<(), IrqError> {
        let id = self.check(irq)?;
        // SGIs are fixed edge-triggered; the GIC supports active-high only.
        if id < SGI_COUNT || polarity == Polarity::ActiveLow {
            return Err(IrqError::Unsupported);
        }
        let frame = if id < FIRST_SPI {
            self.core(Self::this_cpu())?.1.offset(SGI_FRAME)
        } else {
            self.distributor
        };

        let _guard = self.rmw.lock();
        let reg = ICFGR + (id as usize / 16) * 4;
        let shift = (id % 16) * 2;
        let mut value = frame.read32(reg) & !(0b11 << shift);
        if trigger == Trigger::Edge {
            value |= 0b10 << shift;
        }
        frame.write32(reg, value);
        Ok(())
    }

    fn translate(&self, cells: &[u32]) -> Result<IrqSpec, IrqError> {
        let spec = gic::translate(cells)?;
        self.check(spec.irq)?;
        Ok(spec)
    }

    fn set_affinity(&self, irq: Irq, cpu: CpuId) -> Result<(), IrqError> {
        let id = self.check(irq)?;
        // Only SPIs are routable.
        if id < FIRST_SPI {
            return Err(IrqError::Unsupported);
        }
        let (affinity, _) = self.core(cpu.index())?;
        write_route(self.distributor, id, affinity);
        Ok(())
    }

    fn acknowledge(&self, _cpu_vector: Option<u32>) -> Option<Claim> {
        let iar = cpu_interface::acknowledge();
        let id = iar & 0x00FF_FFFF;
        // 1020–1023 are spurious and must not be EOI'd. LPIs are never enabled.
        (id < FIRST_SPECIAL_ID).then_some(Claim { irq: Irq(id), raw: iar })
    }

    fn end_of_interrupt(&self, claim: Claim) {
        cpu_interface::end_of_interrupt(claim.raw);
    }

    fn software_irq(&self, n: u8) -> Option<Irq> {
        ((n as u32) < SGI_COUNT).then_some(Irq(n as u32))
    }

    fn raise_self(&self, irq: Irq) -> Result<(), IrqError> {
        self.raise_on(irq, IpiTarget::Cpu(CpuId(Self::this_cpu() as u32)))
    }

    fn raise_on(&self, irq: Irq, target: IpiTarget) -> Result<(), IrqError> {
        if irq.0 >= SGI_COUNT {
            return Err(IrqError::Unsupported);
        }
        let value = match target {
            IpiTarget::Cpu(cpu) => sgi_to(irq.0, self.core(cpu.index())?.0),
            IpiTarget::AllOthers => SGI_ALL_OTHERS | u64::from(irq.0) << 24,
        };
        cpu_interface::send_sgi(value);
        Ok(())
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let property = |name| dev.fdt().and_then(|node| node.property(name));

    // `reg` lists the distributor, then each redistributor region.
    let distributor = dev.mem(0)?.mmio();
    let region_count = property("#redistributor-regions").and_then(|p| p.as_u32()).unwrap_or(1) as usize;
    let mut regions = [None; MAX_REDISTRIBUTOR_REGIONS];
    for (index, region) in regions.iter_mut().take(region_count).enumerate() {
        let window = dev.mem(1 + index)?;
        *region = Some(Region { base: window.mmio(), len: window.len() });
    }
    let stride = property("redistributor-stride").and_then(|p| p.as_u64()).map(|stride| stride as usize);

    let typer = distributor.read32(GICD_TYPER);
    let irq_count = (((typer & 0x1F) + 1) * 32).min(FIRST_SPECIAL_ID);

    let gic = GicV3 {
        distributor,
        regions,
        stride,
        irq_count,
        rmw: IrqSpinLock::new(()),
        cores: [const {
            Core {
                offset: AtomicUsize::new(0),
                region: AtomicUsize::new(0),
                affinity: AtomicU32::new(0),
                online: AtomicU32::new(0),
            }
        }; MAX_CPUS],
    };
    gic.init_distributor().map_err(|_| ProbeError::InitFailed)?;
    interrupt_controller::register(dev, gic);
    Ok(())
}

driver! {
    name: "gic-v3",
    matches: [Match::Fdt("arm,gic-v3")],
    probe: probe,
}
