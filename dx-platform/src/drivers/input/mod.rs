#[cfg(all(feature = "driver-i8042", target_arch = "x86_64"))]
/// PC PS/2 keyboard controller (i8042).
pub mod i8042;
