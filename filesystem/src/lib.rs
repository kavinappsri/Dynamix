//! Storage above the drivers: block devices, the block cache, partitions, the
//! VFS and the filesystems.
//!
//! Drivers depend on this crate; it never depends on them.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod block;
pub mod cache;
pub mod fat32;
pub mod partition;
pub mod probe;
pub mod ramfs;
mod sync;
pub mod vfs;
pub mod volume;
