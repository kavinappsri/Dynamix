//! ACPI errors.

use core::fmt;

/// ACPI operation failure. Unmapped ACPICA statuses are kept as-is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AcpiError {
    /// ACPICA or its namespace is not ready.
    NotReady,
    /// `init` was already called.
    AlreadyStarted,
    /// Table, object, or device not found (`AE_NOT_FOUND`).
    NotFound,
    /// ACPICA ran out of memory (`AE_NO_MEMORY`).
    NoMemory,
    /// ACPICA did not like an argument (`AE_BAD_PARAMETER`).
    BadParameter,
    /// ACPICA says it is there already (`AE_ALREADY_EXISTS`).
    AlreadyExists,
    /// Unsupported feature (`AE_NOT_IMPLEMENTED`).
    NotImplemented,
    /// Operation timed out (`AE_TIME`).
    Timeout,
    /// AML error; value is ACPICA's status code.
    Aml(u32),
    /// Any other ACPICA status code.
    Status(u32),
}

impl fmt::Display for AcpiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AcpiError::NotReady => write!(f, "ACPI is not ready for that yet"),
            AcpiError::AlreadyStarted => write!(f, "ACPI was already started"),
            AcpiError::NotFound => write!(f, "not found"),
            AcpiError::NoMemory => write!(f, "out of memory"),
            AcpiError::BadParameter => write!(f, "bad parameter"),
            AcpiError::AlreadyExists => write!(f, "already exists"),
            AcpiError::NotImplemented => write!(f, "not implemented"),
            AcpiError::Timeout => write!(f, "timed out"),
            AcpiError::Aml(code) | AcpiError::Status(code) => {
                write!(f, "{} ({:#06x})", status_name(*code), code)
            }
        }
    }
}

impl core::error::Error for AcpiError {}

fn status_name(code: u32) -> &'static str {
    super::raw::status_name(code)
}