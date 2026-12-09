//! Evaluating ACPI AML objects.

use alloc::vec::Vec;
use core::mem::{MaybeUninit, size_of};
use core::ptr::{self, NonNull};
use core::slice;

use acpica_sys as sys;

use super::namespace::Device;
use super::raw::{c_name, check};
use super::AcpiError;

impl Device {
    /// Runs the no-argument method `name` and discards its result.
    pub fn evaluate(&self, name: &str) -> Result<(), AcpiError> {
        let name = c_name::<32>(name)?;
        // SAFETY: valid handle, NUL-terminated name, and no argument or result buffers.
        check(unsafe {
            sys::AcpiEvaluateObject(self.handle.as_ptr(), name.as_ptr().cast_mut().cast(), ptr::null_mut(), ptr::null_mut())
        })
    }

    /// Evaluates `name` as an integer.
    pub fn evaluate_integer(&self, name: &str) -> Result<u64, AcpiError> {
        let name = c_name::<32>(name)?;
        let mut object = MaybeUninit::<sys::ACPI_OBJECT>::zeroed();
        let mut buffer =
            sys::ACPI_BUFFER { Length: size_of::<sys::ACPI_OBJECT>() as _, Pointer: object.as_mut_ptr().cast() };

        // SAFETY: valid handle and NUL-terminated name; the buffer fits an integer object.
        check(unsafe {
            sys::AcpiEvaluateObjectTyped(
                self.handle.as_ptr(),
                name.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                &mut buffer,
                sys::ACPI_TYPE_INTEGER,
            )
        })?;
        // SAFETY: successful typed evaluation wrote an integer object.
        Ok(unsafe { (*object.as_ptr()).Integer.Value })
    }

    /// Returns device references in `_DEP`. Runs AML.
    pub fn dependencies(&self) -> Result<Vec<Device>, AcpiError> {
        let name = c_name::<32>("_DEP")?;
        // A length of -1 lets ACPICA allocate the buffer.
        let mut buffer = sys::ACPI_BUFFER { Length: usize::MAX as _, Pointer: ptr::null_mut() };

        // SAFETY: valid handle and NUL-terminated name; ACPICA fills `buffer`.
        check(unsafe {
            sys::AcpiEvaluateObjectTyped(
                self.handle.as_ptr(),
                name.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                &mut buffer,
                sys::ACPI_TYPE_PACKAGE,
            )
        })?;
        let result = ReturnBuffer(NonNull::new(buffer.Pointer).ok_or(AcpiError::NotFound)?);

        // SAFETY: successful typed evaluation returned a package; `result`
        // keeps its elements' allocation alive.
        let elements = unsafe {
            let package = (*result.0.as_ptr().cast::<sys::ACPI_OBJECT>()).Package;
            if package.Elements.is_null() {
                &[][..]
            } else {
                slice::from_raw_parts(package.Elements, package.Count as usize)
            }
        };

        let mut devices = Vec::new();
        for element in elements {
            // SAFETY: `Type` is the tag at the start of every union variant.
            if unsafe { element.Type } != sys::ACPI_TYPE_LOCAL_REFERENCE {
                continue;
            }
            // SAFETY: the tag identifies `Reference` as the active variant.
            let handle = unsafe { element.Reference.Handle };
            if let Some(handle) = NonNull::new(handle) {
                devices.try_reserve(1).map_err(|_| AcpiError::NoMemory)?;
                devices.push(Device { handle });
            }
        }
        Ok(devices)
    }
}

/// ACPICA result buffer, freed on drop.
struct ReturnBuffer(NonNull<core::ffi::c_void>);

impl Drop for ReturnBuffer {
    fn drop(&mut self) {
        // SAFETY: allocated by ACPICA through `AcpiOsAllocate`, freed once.
        unsafe { crate::firmware::acpi::osl::AcpiOsFree(self.0.as_ptr().cast()) };
    }
}
