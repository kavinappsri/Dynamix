//! Power-off requests.

use crate::util::error::impl_error;
use crate::device::class::system_power;

/// Why a power request failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerError {
    /// The controller does not support the request.
    Unsupported,
    /// The request was made and did not take effect.
    Failed,
}

impl_error!(PowerError {
    Self::Unsupported => "not supported by the power controller",
    Self::Failed => "the request did not take effect",
});

/// Returns whether a power controller is available.
pub fn is_available() -> bool {
    system_power::primary().is_some()
}

/// Requests power-off; returns if unavailable or the request fails.
pub fn system_off() {
    if let Some(power) = system_power::primary() {
        let _ = power.power_off();
    }
}
