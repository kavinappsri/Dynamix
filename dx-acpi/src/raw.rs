//! Converts ACPICA statuses and strings to Rust types.

use core::ffi::CStr;

use acpica_sys as sys;

use super::AcpiError;

/// ACPICA name for a status code.
pub(super) fn status_name(status: u32) -> &'static str {
    // SAFETY: ACPICA returns a non-null, static, NUL-terminated string.
    unsafe { CStr::from_ptr(sys::AcpiFormatException(status)) }.to_str().unwrap_or("AE_?")
}

/// Status-code class mask and AML class.
const CODE_CLASS_MASK: u32 = 0xF000;
const CODE_CLASS_AML: u32 = 0x3000;

impl AcpiError {
    /// Maps a failed `ACPI_STATUS` to [`AcpiError`].
    pub(super) fn from_status(status: u32) -> Self {
        match status {
            sys::AE_NOT_FOUND | sys::AE_NOT_EXIST => AcpiError::NotFound,
            sys::AE_NO_MEMORY => AcpiError::NoMemory,
            sys::AE_BAD_PARAMETER => AcpiError::BadParameter,
            sys::AE_ALREADY_EXISTS => AcpiError::AlreadyExists,
            sys::AE_NOT_IMPLEMENTED | sys::AE_SUPPORT => AcpiError::NotImplemented,
            sys::AE_TIME => AcpiError::Timeout,
            code if code & CODE_CLASS_MASK == CODE_CLASS_AML => AcpiError::Aml(code),
            code => AcpiError::Status(code),
        }
    }
}

/// Converts `ACPI_SUCCESS` to `Result`.
pub(super) fn check(status: u32) -> Result<(), AcpiError> {
    if sys::acpi_success(status) { Ok(()) } else { Err(AcpiError::from_status(status)) }
}

/// Copies `name` into an `N`-byte NUL-terminated buffer.
pub(super) fn c_name<const N: usize>(name: &str) -> Result<[u8; N], AcpiError> {
    if name.is_empty() || name.len() >= N || name.bytes().any(|byte| byte == 0) {
        return Err(AcpiError::BadParameter);
    }
    let mut buffer = [0u8; N];
    buffer[..name.len()].copy_from_slice(name.as_bytes());
    Ok(buffer)
}
