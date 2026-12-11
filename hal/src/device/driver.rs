//! Driver matching and linker table

use core::fmt;

use crate::device::Device;

/// What a driver says it can drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    Fdt(&'static str),
    Acpi(&'static str),
    /// Hardware described by an ACPI table
    AcpiTable(&'static str),
    Spawned(&'static str),
}

/// A driver: what it handles, and how to start it on a device.
#[derive(Debug)]
pub struct DriverInfo {
    pub name: &'static str,
    pub matches: &'static [Match],
    /// Called once for each device this driver matches and wins. On `Ok` the
    /// driver has registered whatever it provides, e.g. with
    /// [`crate::device::class::serial::register`].
    pub probe: fn(&'static Device) -> Result<(), ProbeError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeError {
    Defer,
    MissingResource,
    MappingFailed,
    Firmware,
    NotPresent,
    InitFailed,
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ProbeError::Defer => "waiting for a dependency",
            ProbeError::MissingResource => "missing resource",
            ProbeError::MappingFailed => "mapping failed",
            ProbeError::Firmware => "bad firmware description",
            ProbeError::NotPresent => "hardware not present",
            ProbeError::InitFailed => "initialization failed",
        })
    }
}

impl core::error::Error for ProbeError {}

/// Adds a driver to the driver table.
///
/// ```ignore
/// driver! {
///     name: "pl011",
///     matches: [Match::Fdt("arm,pl011")],
///     probe: probe,
/// }
/// ```
#[macro_export]
macro_rules! driver {
    (name: $name:literal, matches: [$($matched:expr),+ $(,)?], probe: $probe:path $(,)?) => {
        const _: () = {
            #[used]
            #[unsafe(link_section = ".drivers")]
            static DRIVER: $crate::device::driver::DriverInfo = $crate::device::driver::DriverInfo {
                name: $name,
                matches: &[$($matched),+],
                probe: $probe,
            };
        };
    };
}

/// Every driver linked into this kernel.
pub fn table() -> &'static [DriverInfo] {
    unsafe extern "C" {
        static __start_drivers: u8;
        static __stop_drivers: u8;
    }
    let (start, end) = (core::ptr::addr_of!(__start_drivers), core::ptr::addr_of!(__stop_drivers));

    let count = (end as usize).saturating_sub(start as usize) / size_of::<DriverInfo>();
    // SAFETY: the linker placed `count` consecutive `DriverInfo`s between the
    // two boundaries
    unsafe { core::slice::from_raw_parts(start.cast::<DriverInfo>(), count) }
}
