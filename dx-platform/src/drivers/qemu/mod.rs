/// QEMU firmware configuration (`fw_cfg`) support.
#[cfg(feature = "driver-fw-cfg")]
mod fw_cfg;
/// QEMU RAM framebuffer driver.
#[cfg(feature = "driver-ramfb")]
mod ramfb;