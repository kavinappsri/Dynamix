//! RK3126/RK3128 power management unit (PMU) driver.

use dx_base::util::error::impl_error;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use dx_base::mem::addr::{PhysAddr, PhysRange};
use crate::device::{Device, Resource};
use dx_base::util::mmio::Mmio;
use crate::device::provider;
use dx_kcore::runtime::timer::delay_ms;

/// PMU `compatible` string, also used for the fallback device.
const COMPATIBLE: &str = "rockchip,rk3128-pmu";

/// Fallback register address when the device tree omits the PMU.
const FALLBACK_BASE: usize = 0x2000_4000;
const FALLBACK_SIZE: usize = 0x100;

/// Why a power domain request failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PowerDomainError {
    /// The controller did not confirm the requested change in time.
    Timeout,
}

impl_error!(PowerDomainError {
    Self::Timeout => "timed out waiting for the power domain",
});

const PMU_PWRDN_CON: usize = 0x04;
const PMU_PWRDN_ST: usize = 0x08;
const PMU_IDLE_REQ: usize = 0x0c;
const PMU_IDLE_ST: usize = 0x10;

/// Delay between status polls.
const POLL_STEP_MS: u64 = 1;
/// Number of `POLL_STEP_MS` steps before giving up.
const POLL_MAX_ITERS: u32 = 100;

struct DomainBits {
    /// Bit in `PMU_PWRDN_CON` and `PMU_PWRDN_ST`.
    pwr_bit: u32,
    /// Bit in `PMU_IDLE_REQ` and corresponding finish bit in `PMU_IDLE_ST`.
    idle_bit: u32,
}

/// Power domains supported by this driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Rk3126PowerDomain {
    /// Video I/O: VOP, VIP, IEP, RGA, EBC, MIPI-DSI, HDMI.
    Vio = 0,
    /// 3D GPU.
    Gpu = 1,
    /// Video encode/decode (VEPU/VDPU).
    Video = 2,
}

impl Rk3126PowerDomain {
    /// Returns the control and status bits for this domain.
    const fn bits(self) -> DomainBits {
        match self {
            Self::Vio => DomainBits { pwr_bit: 3, idle_bit: 2 },
            Self::Gpu => DomainBits { pwr_bit: 1, idle_bit: 3 },
            Self::Video => DomainBits { pwr_bit: 2, idle_bit: 1 },
        }
    }
}

pub struct Rk3126Pmu {
    regs: Mmio,
}

impl Rk3126Pmu {
    fn new(regs: Mmio) -> Self {
        Self { regs }
    }

    /// Sets or clears one bit at `offset`.
    fn set_bit(&self, offset: usize, bit: u32, set: bool) {
        let current = self.regs.read32(offset);
        let updated = if set {
            current | (1 << bit)
        } else {
            current & !(1 << bit)
        };
        self.regs.write32(offset, updated);
    }

    /// Polls a bit until it matches `want`, with a delay between attempts.
    fn poll_bit(&self, offset: usize, bit: u32, want: bool) -> Result<(), PowerDomainError> {
        for _ in 0..POLL_MAX_ITERS {
            let bit_set = (self.regs.read32(offset) >> bit) & 1 != 0;
            if bit_set == want {
                return Ok(());
            }
            delay_ms(POLL_STEP_MS);
        }
        Err(PowerDomainError::Timeout)
    }
}

impl Rk3126Pmu {
    /// Powers a domain on, blocking until the controller confirms it.
    pub fn power_on(&self, domain: Rk3126PowerDomain) -> Result<(), PowerDomainError> {
        let bits = domain.bits();

        // Clear the power-down bit.
        self.set_bit(PMU_PWRDN_CON, bits.pwr_bit, false);
        self.poll_bit(PMU_PWRDN_ST, bits.pwr_bit, false)?;

        // Clear the idle request and wait for both status bits to clear.
        self.set_bit(PMU_IDLE_REQ, bits.idle_bit, false);
        self.poll_bit(PMU_IDLE_ST, bits.idle_bit, false)?;
        self.poll_bit(PMU_IDLE_ST, bits.idle_bit + 16, false)?;

        Ok(())
    }

    /// Powers a domain off, blocking until the controller confirms it.
    pub fn power_off(&self, domain: Rk3126PowerDomain) -> Result<(), PowerDomainError> {
        let bits = domain.bits();

        // Flush in-flight transactions before cutting power.
        self.set_bit(PMU_IDLE_REQ, bits.idle_bit, true);
        self.poll_bit(PMU_IDLE_ST, bits.idle_bit, true)?;
        self.poll_bit(PMU_IDLE_ST, bits.idle_bit + 16, true)?;

        // Assert the power-down bit and wait for the status bit to follow.
        self.set_bit(PMU_PWRDN_CON, bits.pwr_bit, true);
        self.poll_bit(PMU_PWRDN_ST, bits.pwr_bit, true)?;

        Ok(())
    }

    /// Whether `domain` is powered on now.
    pub fn is_powered_on(&self, domain: Rk3126PowerDomain) -> bool {
        let bits = domain.bits();
        let powered_down = (self.regs.read32(PMU_PWRDN_ST) >> bits.pwr_bit) & 1 != 0;
        !powered_down
    }
}

/// Returns the PMU, spawning a fallback device if needed.
pub fn obtain(consumer: &'static Device) -> Result<&'static Rk3126Pmu, ProbeError> {
    let registers = Resource::Mem(PhysRange::new(PhysAddr::new(FALLBACK_BASE), FALLBACK_SIZE));
    let device = consumer.spawn_once("rk3126-pmu", &[COMPATIBLE], &[registers]);
    provider::get(device)
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let regs = dev.mem(0)?.mmio();
    provider::register(dev, Rk3126Pmu::new(regs));
    Ok(())
}

driver! {
    name: "rk3126-pmu",
    matches: [Match::Fdt(COMPATIBLE), Match::Spawned(COMPATIBLE)],
    probe: probe,
}
