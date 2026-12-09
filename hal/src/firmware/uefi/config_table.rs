//! Locates and validates the RSDP in the EFI Configuration Table.

use crate::util::error::impl_error;
use super::types::{EfiConfigurationTable, EfiGuid, EfiSystemTable, EFI_ACPI_10_TABLE_GUID, EFI_ACPI_20_TABLE_GUID};

/// RSDP lookup errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RsdpError {
    /// No ACPI configuration table entry.
    NotFound,
    /// The RSDP's signature or checksum is wrong.
    Invalid,
}

impl_error!(RsdpError {
    Self::NotFound => "no ACPI table in the UEFI configuration tables",
    Self::Invalid => "the RSDP signature or checksum is wrong",
});

/// Finds the ACPI 2.0 RSDP entry, falling back to ACPI 1.0.
///
/// # Safety
/// `system_table` must be the valid system table handed to `efi_main`.
pub unsafe fn locate_rsdp(system_table: *const EfiSystemTable) -> Result<*const core::ffi::c_void, RsdpError> {
    // SAFETY: upheld by the caller.
    let system_table = unsafe { &*system_table };

    if system_table.configuration_table.is_null() {
        return Err(RsdpError::NotFound);
    }

    // SAFETY: firmware guarantees `number_of_table_entries` valid entries.
    let entries = unsafe {
        core::slice::from_raw_parts(system_table.configuration_table, system_table.number_of_table_entries)
    };

    let find = |guid: &EfiGuid| {
        entries
            .iter()
            .find(|entry: &&EfiConfigurationTable| entry.vendor_guid == *guid)
            .map(|entry| entry.vendor_table as *const core::ffi::c_void)
    };

    find(&EFI_ACPI_20_TABLE_GUID)
        .or_else(|| find(&EFI_ACPI_10_TABLE_GUID))
        .ok_or(RsdpError::NotFound)
}

/// Size of the ACPI 1.0 RSDP.
const RSDP_V1_LEN: usize = 20;
const RSDP_REVISION: usize = 15;
const RSDP_LENGTH: usize = 20;
/// Accepted ACPI 2.0 RSDP size range.
const RSDP_V2_MIN_LEN: usize = 36;
const RSDP_V2_MAX_LEN: usize = 4096;

/// Validates the RSDP signature and checksums, then returns its revision.
///
/// # Safety
/// `rsdp` must point to readable RSDP memory while Boot Services are alive.
pub unsafe fn check_rsdp(rsdp: *const core::ffi::c_void) -> Result<u8, RsdpError> {
    let sum = |bytes: &[u8]| bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));

    // SAFETY: every RSDP revision is at least 20 bytes long.
    let v1 = unsafe { core::slice::from_raw_parts(rsdp.cast::<u8>(), RSDP_V1_LEN) };
    if &v1[..8] != b"RSD PTR " || sum(v1) != 0 {
        return Err(RsdpError::Invalid);
    }

    let revision = v1[RSDP_REVISION];
    if revision >= 2 {
        // SAFETY: revision 2+ includes the length field at offset 20.
        let length = unsafe { core::ptr::read_unaligned(rsdp.cast::<u8>().add(RSDP_LENGTH).cast::<u32>()) } as usize;
        if !(RSDP_V2_MIN_LEN..=RSDP_V2_MAX_LEN).contains(&length) {
            return Err(RsdpError::Invalid);
        }
        // SAFETY: the RSDP reports `length` readable bytes.
        let whole = unsafe { core::slice::from_raw_parts(rsdp.cast::<u8>(), length) };
        if sum(whole) != 0 {
            return Err(RsdpError::Invalid);
        }
    }
    Ok(revision)
}
