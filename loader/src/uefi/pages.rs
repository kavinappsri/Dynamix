//! firmware page allocation

use crate::uefi::impl_error;
use crate::uefi::types::{efi_is_error, EfiBootServices, EfiMemoryType, EfiStatus, ALLOCATE_ANY_PAGES};

pub const PAGE_SIZE: u64 = 4096;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocError(pub EfiStatus);

impl_error!(AllocError {
    Self(status) => "AllocatePages failed with status {status:#x}",
});

/// UEFI Allocate Pages Request
///
/// # Safety
/// `boot_services` must be valid
pub unsafe fn allocate(boot_services: *mut EfiBootServices, memory_type: EfiMemoryType, pages: usize) -> Result<u64, AllocError> {
    let mut address = 0u64;
    // SAFETY: upheld by the caller.
    let status = unsafe { ((*boot_services).allocate_pages)(ALLOCATE_ANY_PAGES, memory_type, pages, &mut address) };
    if efi_is_error(status) { Err(AllocError(status)) } else { Ok(address) }
}

/// UEFI Free Pages Request
///
/// # Safety
/// `boot_services` must be valid, and the pages must have been allocated
pub unsafe fn free(boot_services: *mut EfiBootServices, address: u64, pages: usize) {
    if pages == 0 {
        return;
    }
    // SAFETY: upheld by the caller.
    let _ = unsafe { ((*boot_services).free_pages)(address, pages) };
}