//! Registry of bound block devices.
//!
//! The [`BlockDevice`] trait belongs to [`filesystem::block`], whose layer uses
//! it; it is re-exported here for drivers.

use crate::device::Device;
use crate::device::registry::{Class, Entry};
pub use filesystem::block::{BlockDevice, BlockError};
use dx_base::util::append_list::Iter;

static DISKS: Class<dyn BlockDevice> = Class::new();

/// Bound block devices, in registration order.
pub fn iter() -> Iter<Entry<dyn BlockDevice>> {
    DISKS.iter()
}

/// Registers the block device started on `device` by a driver's probe.
pub fn register_static(device: &'static Device, disk: &'static dyn BlockDevice) {
    DISKS.register(device, disk);
}
