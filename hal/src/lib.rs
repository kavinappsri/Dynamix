#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

//! Hardware abstractions used by the DynamixOS early-boot kernel.
//!
//! The crate is `no_std` and deliberately small. It provides:
//!
//! * the architecture backends (`arch`) and the boot path (`boot`, plus each
//!   backend's entry point), ending in a [`firmware::boot_info::BootInfo`] passed to the kernel's the kernel entry point;
//! * what the firmware says about the machine (`firmware`): the device tree,
//!   ACPI (via ACPICA, built for every architecture) and the boot information;
//! * the device model ([`device`]): turns a device tree or the ACPI namespace
//!   into devices and probes drivers for them. It also holds the device
//!   classes ([`device::class`]) and the driver table ([`device::driver`]);
//! * memory (`mem`): addresses, physical memory manager, heap and MMU;
//! * runtime services (`runtime`): interrupt dispatch, timers, deferred work,
//!   logging, fault reporting and power;
//! * small shared building blocks (`util`), and the drivers themselves
//!   (`drivers`).
//!
//! # Examples
//!
//! ```ignore
//! hal::device::init(hardware)?;
//!
//! let uart = hal::device::class::serial::primary().expect("no serial port");
//! uart.write_byte(b'!');
//! ```

extern crate alloc;

pub mod arch;
pub mod boot;
pub mod device;
pub mod drivers;
pub mod firmware;
pub mod mem;
pub mod runtime;
pub mod util;
