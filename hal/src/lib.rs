//! Hardware Abstraction Layer (HAL)

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod arch;
pub mod boot;
pub mod device;
pub mod drivers;
pub mod firmware;
pub mod mem;
pub mod runtime;
pub mod util;
