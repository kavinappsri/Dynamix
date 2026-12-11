//! `ExitBootServices`

use crate::uefi::impl_error;
use crate::uefi::memory_map::{MemoryMap, MemoryMapError};
use crate::uefi::types::{EfiBootServices, EfiHandle, EfiStatus, EFI_INVALID_PARAMETER, efi_is_error};

const EXIT_BOOT_SERVICES_ATTEMPTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitBootServicesError {
    MemoryMap(MemoryMapError),
    Exit(EfiStatus),
}

impl_error!(ExitBootServicesError {
    Self::MemoryMap(error) => "fetching the memory map failed: {error}",
    Self::Exit(status) => "ExitBootServices failed with status {status:#x}",
});

impl From<MemoryMapError> for ExitBootServicesError {
    fn from(error: MemoryMapError) -> Self {
        Self::MemoryMap(error)
    }
}

/// Calls UEFI `ExitBootServices` with memory map
///
/// # Safety
/// `image_handle` must be the handle `efi_main` was given, and `boot_services` must be valid 
pub unsafe fn exit_boot_services(
    image_handle: EfiHandle,
    boot_services: *mut EfiBootServices,
    map: &mut MemoryMap,
) -> Result<(), ExitBootServicesError> {
    let mut last_status = EFI_INVALID_PARAMETER;

    for _ in 0..EXIT_BOOT_SERVICES_ATTEMPTS {
        // SAFETY: upheld by caller
        unsafe { map.refresh(boot_services) }.map_err(ExitBootServicesError::MemoryMap)?;

        // SAFETY: as above; `map.map_key` is from the call just made.
        let status = unsafe { ((*boot_services).exit_boot_services)(image_handle, map.map_key) };

        if !efi_is_error(status) {
            return Ok(());
        }

        last_status = status;
        if status != EFI_INVALID_PARAMETER {
            break;
        }
    }

    Err(ExitBootServicesError::Exit(last_status))
}
