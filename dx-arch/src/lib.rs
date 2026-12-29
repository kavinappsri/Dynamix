#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

#[doc(hidden)]
pub use dx_base as __dx_base;

pub mod arch;
pub mod boot;
pub mod sync;
