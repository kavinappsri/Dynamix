//! Matches devices to drivers and runs their probes.

use alloc::vec::Vec;

use super::{Device, Origin, State};
use crate::device::driver::{self, DriverInfo, Match, ProbeError};
use crate::device::class::interrupt_controller;
use dx_kcore::runtime::interrupts::{self, IrqError};
use dx_kcore::runtime::klog::{self, Level};

/// Results of [`super::init`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Enumerated devices.
    pub devices: usize,
    /// Bound devices.
    pub bound: usize,
    /// Matched devices that failed to start or remained deferred.
    pub failed: usize,
}

/// Returns the best matching ID's position; lower positions are more specific.
fn score(device: &Device, driver: &DriverInfo) -> Option<usize> {
    driver
        .matches
        .iter()
        .filter_map(|wanted| {
            let id = match (wanted, device.origin()) {
                (Match::Fdt(id), Origin::Fdt(_)) => *id,
                (Match::Acpi(id), Origin::Acpi(_)) => *id,
                (Match::AcpiTable(id), Origin::AcpiTable) => *id,
                (Match::Spawned(id), Origin::Spawned { .. }) => *id,
                (Match::Pci(id), Origin::Pci { .. }) => *id,
                _ => return None,
            };
            device.ids().iter().position(|have| have == id)
        })
        .min()
}

/// Tries matching drivers, best fit first. Returns whether one bound.
fn attempt(device: &'static Device, table: &'static [DriverInfo]) -> bool {
    let mut candidates: Vec<(usize, &'static DriverInfo)> = table
        .iter()
        .filter_map(|driver| score(device, driver).map(|score| (score, driver)))
        .collect();
    // Preserve table order for equally good matches.
    candidates.sort_by_key(|(score, _)| *score);

    if candidates.is_empty() {
        device.set_state(State::NoDriver);
        return false;
    }

    let mut last_error = None;
    for (_, driver) in candidates {
        match (driver.probe)(device) {
            Ok(()) => {
                device.set_state(State::Bound(driver.name));
                klog::log(&klog::KERNEL, Level::Info, format_args!("{}: bound to {}", device.name(), driver.name));
                return true;
            }
            Err(ProbeError::Defer) => {
                device.set_state(State::Deferred(driver.name));
                return false;
            }
            Err(error) => {
                klog::log(
                    &klog::KERNEL,
                    Level::Warn,
                    format_args!("{}: {} did not start: {}", device.name(), driver.name, error),
                );
                last_error = Some((driver.name, error));
            }
        }
    }

    if let Some((name, error)) = last_error {
        device.set_state(State::Failed(name, error));
    }
    false
}

/// Repeats probing until no new device binds, retrying deferred drivers.
pub(super) fn probe_all() -> Report {
    let table = driver::table();

    loop {
        let mut progress = false;
        for device in super::devices() {
            if matches!(device.state(), State::Pending | State::Deferred(_)) {
                progress |= attempt(device, table);
            }
        }

        if !interrupts::is_ready() {
            let started = interrupt_controller::primary()
                .ok_or(IrqError::NoController)
                .and_then(interrupts::install);
            match started {
                Ok(()) => progress = true,
                Err(IrqError::NoController) => {}
                Err(error) => klog::log(
                    &klog::KERNEL,
                    Level::Warn,
                    format_args!("interrupt controller did not start: {:?}", error),
                ),
            }
        }

        if !progress {
            break;
        }
    }

    let mut report = Report::default();
    for device in super::devices() {
        report.devices += 1;
        match device.state() {
            State::Bound(_) => report.bound += 1,
            State::Failed(..) => report.failed += 1,
            State::Deferred(driver) => {
                report.failed += 1;
                klog::log(
                    &klog::KERNEL,
                    Level::Warn,
                    format_args!("{}: {} is still waiting for a dependency", device.name(), driver),
                );
            }
            State::Pending | State::NoDriver => {}
        }
    }
    report
}
