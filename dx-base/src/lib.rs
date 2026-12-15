//! Plain data, errors and pure helpers shared by every other crate.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod firmware;
pub mod framebuffer;
pub mod mem;
pub mod util;
