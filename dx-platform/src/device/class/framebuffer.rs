//! Registry of bound framebuffers.
//!
//! The [`Framebuffer`] trait lives with the firmware framebuffer, which also
//! implements it; it is re-exported here for drivers.

use alloc::boxed::Box;

use crate::device::Device;
use crate::device::registry::{Class, Entry};
pub use dx_base::framebuffer::{Framebuffer, FramebufferError};
use dx_base::util::append_list::Iter;

static FRAMEBUFFERS: Class<dyn Framebuffer> = Class::new();

/// The first framebuffer that was bound, if any.
pub fn primary() -> Option<&'static dyn Framebuffer> {
    FRAMEBUFFERS.primary()
}

/// Every framebuffer that was bound, in the order they were bound.
pub fn iter() -> Iter<Entry<dyn Framebuffer>> {
    FRAMEBUFFERS.iter()
}

/// Called by a driver's probe to hand over the framebuffer it started on `device`.
pub fn register(device: &'static Device, framebuffer: impl Framebuffer + 'static) -> &'static dyn Framebuffer {
    let framebuffer: &'static dyn Framebuffer = Box::leak(Box::new(framebuffer));
    FRAMEBUFFERS.register(device, framebuffer);
    framebuffer
}
