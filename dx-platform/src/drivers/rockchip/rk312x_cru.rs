//! RK3126/RK3128 clock and reset unit (CRU) driver.
//! Uses hiword writes: the upper 16 bits select which lower bits to update.

use dx_base::util::error::impl_error;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::Device;
use dx_base::util::mmio::Mmio;
use crate::device::provider;

/// Why a clock request failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockError {
    UnreachableRate,
    ParentUnavailable,
}

impl_error!(ClockError {
    Self::UnreachableRate => "the requested clock rate cannot be reached",
    Self::ParentUnavailable => "the parent clock is unavailable",
});

const OSC_HZ: u32 = 24_000_000;

const fn pll_con(index: usize) -> usize {
    index * 0x4
}

const fn clksel_con(index: usize) -> usize {
    index * 0x4 + 0x44
}

const fn clkgate_con(index: usize) -> usize {
    index * 0x4 + 0xd0
}

/// Base offsets of the PLL `CON` blocks. Only CPLL and GPLL are used here.
#[allow(dead_code)]
mod pll_base {
    #[allow(clippy::erasing_op)]
    pub const APLL: usize = 0 * 0x10;
    pub const DPLL: usize = 1 * 0x10;
    pub const CPLL: usize = 2 * 0x10;
    pub const GPLL: usize = 3 * 0x10;
}

// PLLCON0: FBDIV[11:0], POSTDIV1[14:12]
const PLLCON0_FBDIV_MASK: u32 = 0xfff;
const PLLCON0_POSTDIV1_SHIFT: u32 = 12;
const PLLCON0_POSTDIV1_MASK: u32 = 0x7;

// PLLCON1: REFDIV[5:0], POSTDIV2[8:6], DSMPD[12]
const PLLCON1_REFDIV_MASK: u32 = 0x3f;
const PLLCON1_POSTDIV2_SHIFT: u32 = 6;
const PLLCON1_POSTDIV2_MASK: u32 = 0x7;
const PLLCON1_DSMPD_SHIFT: u32 = 12;

/// `DCLK_VOP`: `CLKSEL_CON(27)`, mux bits[1:0], 8-bit divider bits[15:8],
/// gated at `CLKGATE_CON(3)` bit 1.
mod dclk_vop {
    pub const SEL_CON: usize = super::clksel_con(27);
    pub const MUX_SHIFT: u32 = 0;
    pub const MUX_MASK: u32 = 0x3;
    pub const DIV_SHIFT: u32 = 8;
    pub const DIV_MASK: u32 = 0xff;
    pub const GATE_CON: usize = super::clkgate_con(3);
    pub const GATE_BIT: u32 = 1;
}

/// Parent clocks for `DCLK_VOP`, in mux order.
#[derive(Clone, Copy)]
enum VopClockParent {
    Cpll = 0,
    Gpll = 1,
    GpllDiv2 = 2,
    GpllDiv3 = 3,
}

/// `ACLK_LCDC0` gate; its parent rate is controlled by the VIO bus divider.
const ACLK_LCDC0_GATE_CON: usize = clkgate_con(6);
const ACLK_LCDC0_GATE_BIT: u32 = 0;

/// `HCLK_LCDC0` gate; derived from `hclk_vio`.
const HCLK_LCDC0_GATE_CON: usize = clkgate_con(6);
const HCLK_LCDC0_GATE_BIT: u32 = 1;

/// Clock identifiers supported by this driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Rk3126Clock {
    /// VOP pixel (dot) clock.
    DclkVop = 0,
    /// VOP AXI bus clock.
    AclkLcdc0 = 1,
    /// VOP AHB bus clock.
    HclkLcdc0 = 2,
}

pub struct Rk3126Cru {
    regs: Mmio,
}

impl Rk3126Cru {
    fn new(regs: Mmio) -> Self {
        Self { regs }
    }

    /// Writes `value` to the masked field at `offset`.
    fn write_masked(&self, offset: usize, shift: u32, mask: u32, value: u32) {
        let field = (value & mask) << shift;
        let write_mask = mask << (shift + 16);
        self.regs.write32(offset, field | write_mask);
    }

    /// Reads a PLL rate from its divider fields.
    fn pll_rate_hz(&self, base: usize) -> Result<u32, ClockError> {
        let con0 = self.regs.read32(base + pll_con(0));
        let con1 = self.regs.read32(base + pll_con(1));

        let dsmpd = (con1 >> PLLCON1_DSMPD_SHIFT) & 0x01;

        if dsmpd == 0 {
            // Fractional mode also requires the unhandled `PLLCON2.FRAC` field.
            return Err(ClockError::UnreachableRate);
        };

        let fbdiv = con0 & PLLCON0_FBDIV_MASK;
        let postdiv1 = (con0 >> PLLCON0_POSTDIV1_SHIFT) & PLLCON0_POSTDIV1_MASK;
        let refdiv = con1 & PLLCON1_REFDIV_MASK;
        let postdiv2 = (con1 >> PLLCON1_POSTDIV2_SHIFT) & PLLCON1_POSTDIV2_MASK;

        if refdiv == 0 || postdiv1 == 0 || postdiv2 == 0 {
            return Err(ClockError::ParentUnavailable);
        }

        // Widen the VCO calculation to avoid overflow.
        let vco_hz = (OSC_HZ as u64) * (fbdiv as u64) / (refdiv as u64);
        let output_hz = vco_hz / (postdiv1 as u64) / (postdiv2 as u64);

        u32::try_from(output_hz).map_err(|_| ClockError::UnreachableRate)
    }

    /// Returns a parent clock's rate.
    fn vop_parent_rate_hz(&self, parent: VopClockParent) -> Result<u32, ClockError> {
        match parent {
            VopClockParent::Cpll => self.pll_rate_hz(pll_base::CPLL),
            VopClockParent::Gpll => self.pll_rate_hz(pll_base::GPLL),
            VopClockParent::GpllDiv2 => self.pll_rate_hz(pll_base::GPLL).map(|hz| hz / 2),
            VopClockParent::GpllDiv3 => self.pll_rate_hz(pll_base::GPLL).map(|hz| hz / 3),
        }
    }

    /// Selects the closest `DCLK_VOP` rate not above `hz`, preferring CPLL.
    fn best_dclk_vop_divider(&self, hz: u32) -> Result<(VopClockParent, u32, u32), ClockError> {
        const CANDIDATES: [VopClockParent; 4] = [
            VopClockParent::Cpll,
            VopClockParent::Gpll,
            VopClockParent::GpllDiv2,
            VopClockParent::GpllDiv3,
        ];

        let mut best: Option<(VopClockParent, u32, u32)> = None; // (parent, divider, achieved_hz)

        for parent in CANDIDATES {
            let Ok(parent_hz) = self.vop_parent_rate_hz(parent) else {
                continue;
            };
            if parent_hz == 0 {
                continue;
            }

            // The 8-bit field stores divisor minus one, giving divisors 1–256.
            let divisor = (parent_hz / hz).clamp(1, 256);
            let achieved_hz = parent_hz / divisor;

            let is_better = match best {
                None => true,
                Some((_, _, best_hz)) => {
                    // Prefer a rate at or below the target, then the closest rate.
                    let candidate_over = achieved_hz > hz;
                    let best_over = best_hz > hz;
                    match (candidate_over, best_over) {
                        (false, true) => true,
                        (true, false) => false,
                        _ => achieved_hz.abs_diff(hz) < best_hz.abs_diff(hz),
                    }
                }
            };

            if is_better {
                best = Some((parent, divisor, achieved_hz));
            }
        }

        best.ok_or(ClockError::ParentUnavailable)
    }
}

impl Rk3126Cru {
    /// Ungates `clock`.
    pub fn enable(&self, clock: Rk3126Clock) -> Result<(), ClockError> {
        match clock {
            Rk3126Clock::DclkVop => {
                // This family uses CLK_GATE_SET_TO_DISABLE, so zero ungates.
                self.write_masked(dclk_vop::GATE_CON, dclk_vop::GATE_BIT, 0x1, 0);
            }
            Rk3126Clock::AclkLcdc0 => {
                self.write_masked(ACLK_LCDC0_GATE_CON, ACLK_LCDC0_GATE_BIT, 0x1, 0);
            }
            Rk3126Clock::HclkLcdc0 => {
                self.write_masked(HCLK_LCDC0_GATE_CON, HCLK_LCDC0_GATE_BIT, 0x1, 0);
            }
        }
        Ok(())
    }

    /// Gates `clock`.
    pub fn disable(&self, clock: Rk3126Clock) -> Result<(), ClockError> {
        match clock {
            Rk3126Clock::DclkVop => {
                self.write_masked(dclk_vop::GATE_CON, dclk_vop::GATE_BIT, 0x1, 1);
            }
            Rk3126Clock::AclkLcdc0 => {
                self.write_masked(ACLK_LCDC0_GATE_CON, ACLK_LCDC0_GATE_BIT, 0x1, 1);
            }
            Rk3126Clock::HclkLcdc0 => {
                self.write_masked(HCLK_LCDC0_GATE_CON, HCLK_LCDC0_GATE_BIT, 0x1, 1);
            }
        }
        Ok(())
    }

    /// Selects a divider so that `clock` runs as close to `hz` as the
    /// hardware allows it. Returns the rate actually reached.
    pub fn set_rate(&self, clock: Rk3126Clock, hz: u32) -> Result<u32, ClockError> {
        match clock {
            Rk3126Clock::DclkVop => {
                if hz == 0 {
                    return Err(ClockError::UnreachableRate);
                }
                let (parent, divisor, achieved_hz) = self.best_dclk_vop_divider(hz)?;

                self.write_masked(
                    dclk_vop::SEL_CON,
                    dclk_vop::MUX_SHIFT,
                    dclk_vop::MUX_MASK,
                    parent as u32,
                );
                // The field stores divisor minus one.
                self.write_masked(
                    dclk_vop::SEL_CON,
                    dclk_vop::DIV_SHIFT,
                    dclk_vop::DIV_MASK,
                    divisor - 1,
                );

                Ok(achieved_hz)
            }

            Rk3126Clock::AclkLcdc0 | Rk3126Clock::HclkLcdc0 => Err(ClockError::UnreachableRate),
        }
    }

    /// Returns the current rate of `clock`.
    pub fn get_rate(&self, clock: Rk3126Clock) -> Result<u32, ClockError> {
        match clock {
            Rk3126Clock::DclkVop => {
                let con = self.regs.read32(dclk_vop::SEL_CON);
                let mux = (con >> dclk_vop::MUX_SHIFT) & dclk_vop::MUX_MASK;
                let divisor = ((con >> dclk_vop::DIV_SHIFT) & dclk_vop::DIV_MASK) + 1;

                let parent = match mux {
                    0 => VopClockParent::Cpll,
                    1 => VopClockParent::Gpll,
                    2 => VopClockParent::GpllDiv2,
                    _ => VopClockParent::GpllDiv3,
                };

                self.vop_parent_rate_hz(parent).map(|hz| hz / divisor)
            }
            Rk3126Clock::AclkLcdc0 | Rk3126Clock::HclkLcdc0 => Err(ClockError::UnreachableRate),
        }
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let regs = dev.mem(0)?.mmio();
    provider::register(dev, Rk3126Cru::new(regs));
    Ok(())
}

driver! {
    name: "rk3126-cru",
    matches: [Match::Fdt("rockchip,rk3126-cru")],
    probe: probe,
}
