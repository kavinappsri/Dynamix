//! ARM firmware power interface

use alloc::boxed::Box;
use dx_arch::arch::smccc;
use dx_arch::arch::smp::CpuStart;
use crate::driver;
use crate::device::driver::{Match, ProbeError};
use crate::device::class::system_power::{self, SystemPower};
use crate::device::Device;
use dx_kcore::runtime::power::PowerError;
use dx_kcore::runtime::smp;
use dx_kcore::runtime::smp::{CpuStarter, SmpError};

/// PSCI `SYSTEM_OFF`, the 32-bit calling convention's function id.
const SYSTEM_OFF: u32 = 0x8400_0008;
const CPU_ON: u32 = if cfg!(target_pointer_width = "64") { 0xC400_0003 } else { 0x8400_0003 };

/// Conduit selected by the device tree's `method` property.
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
                PsciMethod::Hvc => smccc::hvc(SYSTEM_OFF, [0; 3]),
                PsciMethod::Smc => smccc::smc(SYSTEM_OFF, [0; 3]),
            };
        }
        Err(PowerError::Failed)
    }
}

struct PsciCpus {
    method: PsciMethod,
}

impl CpuStarter for PsciCpus {
    fn start(&self, hw_id: u64, start: CpuStart) -> Result<(), SmpError> {
        let args = [hw_id as usize, start.entry as usize, start.context as usize];
        // SAFETY: `CPU_ON` takes the target CPU, entry point and context ID, and
        // the device tree says which conduit the firmware implements.
        let status = unsafe {
            match self.method {
                PsciMethod::Hvc => smccc::hvc(CPU_ON, args),
                PsciMethod::Smc => smccc::smc(CPU_ON, args),
            }
        };

        match status as u32 as i32 {
            0 => Ok(()),
            code => Err(SmpError::Firmware(code.into())),
        }
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let method = dev
        .fdt()
        .and_then(|node| node.property("method")?.as_str())
        .and_then(PsciMethod::from_property)
        .ok_or(ProbeError::Firmware)?;

    system_power::register(dev, Psci { method });
    smp::offer_starter(Box::leak(Box::new(PsciCpus { method })));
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
