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

/// Requests power-off; returns if unavailable or the request fails.
pub fn system_off() {
    if let Some(power) = CONTROLLER.get() {
        let _ = power.power_off();
    }
}
