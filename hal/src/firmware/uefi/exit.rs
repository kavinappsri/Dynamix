//! Exits UEFI Boot Services, retrying when the memory map key is stale.

use crate::util::error::impl_error;
use super::memory_map::{MemoryMap, MemoryMapError};
use super::types::{self, EfiBootServices, EfiHandle, EfiStatus};

/// Maximum `ExitBootServices` attempts.
const EXIT_BOOT_SERVICES_ATTEMPTS: usize = 4;

/// Why [`exit_boot_services`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitBootServicesError {
    /// Fetching the memory map failed.
    MemoryMap(MemoryMapError),
    /// `ExitBootServices` kept returning an error status.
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

/// Refreshes the memory map and exits Boot Services, retrying stale keys.
///
/// # Safety
/// `image_handle` must be the handle `efi_main` was given, and
/// `boot_services` must remain valid (Boot Services not yet exited).
pub unsafe fn exit_boot_services(
    image_handle: EfiHandle,
    boot_services: *mut EfiBootServices,
    map: &mut MemoryMap,
) -> Result<(), ExitBootServicesError> {
    let mut last_status = types::EFI_INVALID_PARAMETER;

    for _ in 0..EXIT_BOOT_SERVICES_ATTEMPTS {
        // SAFETY: upheld by this function's own contract.
        unsafe { map.refresh(boot_services) }.map_err(ExitBootServicesError::MemoryMap)?;

        // SAFETY: as above; `map.map_key` is from the call just made.
        let status = unsafe { ((*boot_services).exit_boot_services)(image_handle, map.map_key) };

        if !types::efi_is_error(status) {
            return Ok(());
        }

        last_status = status;
        if status != types::EFI_INVALID_PARAMETER {
            break;
        }
    }

    Err(ExitBootServicesError::Exit(last_status))
}
