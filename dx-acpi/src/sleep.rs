//! ACPI sleep states.

/// Supported ACPI sleep state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SleepState {
    /// Soft off.
    S5 = 5,
}