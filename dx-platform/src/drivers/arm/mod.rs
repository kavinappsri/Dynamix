mod gic;
pub mod gic_v2;
#[cfg(all(feature = "driver-gic-v3", any(target_arch = "aarch64", target_arch = "arm")))]
pub mod gic_v3;
// The generic timer and PSCI are architectural, not board-specific.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub mod generic_timer;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub mod psci;
#[cfg(feature = "driver-pl031")]
pub mod pl031;
#[cfg(feature = "driver-pl011")]
/// ARM PrimeCell PL011 UART.
pub mod pl011;