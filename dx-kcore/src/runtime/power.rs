//! Power-off requests.

use dx_base::util::error::impl_error;
use dx_arch::sync::StaticCell;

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

/// System power control: PSCI on ARM and ACPI S5 on x86.
pub trait SystemPower: Sync {
    /// Turns the system off. Success never returns, so anything that comes
    /// back is a failure.
    fn power_off(&self) -> Result<(), PowerError>;
}

/// The controller offered by a driver; see [`offer_controller`].
static CONTROLLER: StaticCell<&'static dyn SystemPower> = StaticCell::uninit();

/// Offers `controller` for power-off. The first offer is kept; later ones are ignored.
/// Called as drivers bind.
pub fn offer_controller(controller: &'static dyn SystemPower) {
    CONTROLLER.get_or_init(|| controller);
}

/// Returns whether a power controller is available.
pub fn is_available() -> bool {
    CONTROLLER.get().is_some()
}

/// Requests power-off. Success never returns, so the return value says why the
/// system is still running.
#[must_use]
pub fn system_off() -> PowerError {
    match CONTROLLER.get() {
        Some(power) => power.power_off().err().unwrap_or(PowerError::Failed),
        None => PowerError::Unsupported,
    }
}
