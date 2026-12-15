//! ACPI table access and POD reads.

use core::marker::PhantomData;
use core::mem::size_of;
use core::ptr::{self, NonNull};

use acpica_sys as sys;

use super::AcpiError;
use super::raw::check;

/// ACPI table signature, including the terminating NUL.
pub(super) trait TableKind {
    const SIGNATURE: &'static [u8; 5];
}

/// ACPICA-mapped table, released when dropped.
pub(super) struct Table<K: TableKind> {
    header: NonNull<sys::ACPI_TABLE_HEADER>,
    length: usize,
    _kind: PhantomData<K>,
}

impl<K: TableKind> Table<K> {
    /// Looks up a table by signature and 1-based `instance`.
    pub(super) fn get(instance: u32) -> Result<Self, AcpiError> {
        let mut found: *mut sys::ACPI_TABLE_HEADER = ptr::null_mut();
        // SAFETY: ACPICA only reads the NUL-terminated signature; `found` is a valid out-pointer.
        check(unsafe { sys::AcpiGetTable(K::SIGNATURE.as_ptr().cast_mut().cast(), instance, &mut found) })?;
        let header = NonNull::new(found).ok_or(AcpiError::NotFound)?;

        // SAFETY: ACPICA mapped the header; its packed length is read unaligned.
        let length = unsafe { ptr::addr_of!((*header.as_ptr()).Length).read_unaligned() } as usize;
        // `Drop` releases the table on every exit path.
        let table = Self { header, length, _kind: PhantomData };
        if length < size_of::<sys::ACPI_TABLE_HEADER>() {
            return Err(AcpiError::BadParameter);
        }
        Ok(table)
    }

    /// Table bytes, including the header.
    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: ACPICA mapped `length` bytes and keeps them mapped until
        // `Drop` calls `AcpiPutTable`; the table is not modified at runtime.
        unsafe { core::slice::from_raw_parts(self.header.as_ptr().cast::<u8>(), self.length) }
    }
}

impl<K: TableKind> Drop for Table<K> {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `AcpiGetTable` and is given back once.
        unsafe { sys::AcpiPutTable(self.header.as_ptr()) };
    }
}

/// Copyable C struct whose fields are integers.
///
/// # Safety
/// Implement only for `Copy` types where every bit pattern is valid.
pub(super) unsafe trait Pod: Copy {}

/// Copies a `T` out of `bytes` at `offset`, or `None` if it does not fit.
pub(super) fn read_pod<T: Pod>(bytes: &[u8], offset: usize) -> Option<T> {
    let end = offset.checked_add(size_of::<T>())?;
    if end > bytes.len() {
        return None;
    }
    // SAFETY: in bounds; all `Pod` bit patterns are valid, and the read is unaligned.
    Some(unsafe { ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<T>()) })
}
