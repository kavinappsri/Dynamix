//! Driver matching and linker table. Drivers declare firmware IDs and a probe function.
//! ELF uses `.drivers`; UEFI collects entries from ordered `.drv$` sections.

use core::fmt;

use crate::device::Device;

/// What a driver says it can drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    /// A device tree `compatible` string.
    Fdt(&'static str),
    /// An ACPI `_HID` or `_CID`.
    Acpi(&'static str),
    /// Hardware described by an ACPI table, matched by its signature.
    AcpiTable(&'static str),
    /// A device announced by another driver with [`Device::spawn`].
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

/// Why a driver did not bind to a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeError {
    /// A dependency is not ready; the device will be retried after another bind.
    Defer,
    /// The device lacks a resource the driver needs.
    MissingResource,
    /// A register window could not be mapped.
    MappingFailed,
    /// The firmware description is invalid or unsupported by this driver.
    Firmware,
    /// The hardware is not there, or did not answer.
    NotPresent,
    /// The hardware did not come up.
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

#[doc(hidden)]
pub mod table {
    /// A PE driver-table boundary marker.
    #[repr(transparent)]
    pub struct TableMarker(pub usize);

    /// Size of a marker; entries start this far after the start marker.
    pub const MARKER_SIZE: usize = size_of::<TableMarker>();

    #[cfg(target_os = "uefi")]
    #[used]
    #[unsafe(link_section = ".drv$a")]
    pub static START: TableMarker = TableMarker(0x4452_5653);

    #[cfg(target_os = "uefi")]
    #[used]
    #[unsafe(link_section = ".drv$z")]
    pub static STOP: TableMarker = TableMarker(0x4452_5645);
}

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
            #[cfg_attr(not(target_os = "uefi"), unsafe(link_section = ".drivers"))]
            #[cfg_attr(target_os = "uefi", unsafe(link_section = ".drv$m"))]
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
    #[cfg(not(target_os = "uefi"))]
    let (start, end) = {
        unsafe extern "C" {
            static __start_drivers: u8;
            static __stop_drivers: u8;
        }
        (core::ptr::addr_of!(__start_drivers), core::ptr::addr_of!(__stop_drivers))
    };

    #[cfg(target_os = "uefi")]
    let (start, end) = (
        (core::ptr::addr_of!(table::START) as *const u8).wrapping_add(table::MARKER_SIZE),
        core::ptr::addr_of!(table::STOP) as *const u8,
    );

    let count = (end as usize).saturating_sub(start as usize) / size_of::<DriverInfo>();
    // SAFETY: the linker placed `count` consecutive `DriverInfo`s between the
    // two boundaries, and nothing else lives there.
    unsafe { core::slice::from_raw_parts(start.cast::<DriverInfo>(), count) }
}
