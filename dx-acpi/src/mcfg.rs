//! ECAM windows from the ACPI MCFG table.

use alloc::vec::Vec;
use core::mem::size_of;

use acpica_sys as sys;

use super::AcpiError;
use super::table::{Table, TableKind, read_pod};

struct McfgKind;

impl TableKind for McfgKind {
    const SIGNATURE: &'static [u8; 5] = sys::ACPI_SIG_MCFG;
}

/// One MCFG allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcamRegion {
    /// Where bus 0 of the segment would be, even if `first_bus` is above it.
    pub base: u64,
    pub segment: u16,
    pub first_bus: u8,
    pub last_bus: u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Entry {
    base: u64,
    segment: u16,
    first_bus: u8,
    last_bus: u8,
    reserved: u32,
}

// SAFETY: integer fields only.
unsafe impl super::table::Pod for Entry {}

/// The entries follow the header and eight reserved bytes.
const ENTRIES_OFFSET: usize = size_of::<sys::ACPI_TABLE_HEADER>() + 8;

pub(super) fn regions() -> Result<Vec<EcamRegion>, AcpiError> {
    let table = Table::<McfgKind>::get(1)?;
    let mut regions = Vec::new();
    let mut offset = ENTRIES_OFFSET;
    while let Some(entry) = read_pod::<Entry>(table.bytes(), offset) {
        regions.push(EcamRegion {
            base: entry.base,
            segment: entry.segment,
            first_bus: entry.first_bus,
            last_bus: entry.last_bus,
        });
        offset += size_of::<Entry>();
    }
    Ok(regions)
}
