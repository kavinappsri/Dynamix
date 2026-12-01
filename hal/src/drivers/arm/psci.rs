//! PSCI, the firmware interface ARM systems use to power off.
//!
//! The node's `method` says whether calls go through `hvc` or `smc`.

use crate::arch::smccc;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::system_power::{self, SystemPower};
use crate::device::Device;
use crate::runtime::power::PowerError;

/// PSCI `SYSTEM_OFF`, the 32-bit calling convention's function id.
const SYSTEM_OFF: u32 = 0x8400_0008;

/// The conduit PSCI calls travel over, as the device tree's `method` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PsciMethod {
    Hvc,
    Smc,
}

impl PsciMethod {
    fn from_property(method: &str) -> Option<Self> {
        match method {
            "hvc" => Some(Self::Hvc),
            "smc" => Some(Self::Smc),
            _ => None,
        }
    }
}

struct Psci {
    method: PsciMethod,
}

impl SystemPower for Psci {
    /// Returns only if the call did not take effect.
    fn power_off(&self) -> Result<(), PowerError> {
        // SAFETY: SYSTEM_OFF takes no arguments, and the device tree says which
        // conduit the firmware implements.
        unsafe {
            match self.method {
                PsciMethod::Hvc => smccc::hvc(SYSTEM_OFF),
                PsciMethod::Smc => smccc::smc(SYSTEM_OFF),
            };
        }
        Err(PowerError::Failed)
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let method = dev
        .fdt()
        .and_then(|node| node.property("method")?.as_str())
        .and_then(PsciMethod::from_property)
        .ok_or(ProbeError::Firmware)?;

    system_power::register(dev, Psci { method });
    Ok(())
}

driver! {
    name: "psci",
    matches: [
        Match::Fdt("arm,psci-1.0"),
        Match::Fdt("arm,psci-0.2"),
        Match::Fdt("arm,psci"),
    ],
    probe: probe,
}
