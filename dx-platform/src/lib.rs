//! The device model and the drivers, with the board feature sets.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod device;
pub mod drivers;
pub mod cpus;
