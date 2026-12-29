//! Per-class lists of bound driver instances.

use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::device::Device;
use dx_base::util::append_list::{AppendList, Iter};

/// A driver instance for a device.
pub struct Entry<T: ?Sized + 'static> {
    pub device: &'static Device,
    pub handle: &'static T,
}

/// Instances of one driver kind, in binding order.
pub struct Class<T: ?Sized + 'static> {
    list: AppendList<Entry<T>>,
    /// The instance to use if firmware selected one.
    preferred: AtomicPtr<Entry<T>>,
}

impl<T: ?Sized + 'static> Class<T> {
    pub const fn new() -> Self {
        Self { list: AppendList::new(), preferred: AtomicPtr::new(ptr::null_mut()) }
    }

    /// Adds an instance and returns its entry.
    pub fn register(&self, device: &'static Device, handle: &'static T) -> &'static Entry<T> {
        self.list.push(Entry { device, handle })
    }

    pub fn iter(&self) -> Iter<Entry<T>> {
        self.list.iter()
    }

    /// Returns the preferred instance, or the first bound instance if none was
    /// preferred.
    pub fn primary(&self) -> Option<&'static T> {
        let preferred = self.preferred.load(Ordering::Acquire);
        if !preferred.is_null() {
            // SAFETY: only `prefer` stores here, and it accepts a `'static`
            // reference, so the entry is never freed.
            return Some(unsafe { (*preferred).handle });
        }
        self.list.first().map(|entry| entry.handle)
    }

    /// Sets `entry` as the preferred instance
    pub fn prefer(&self, entry: &'static Entry<T>) {
        self.preferred.store(ptr::from_ref(entry).cast_mut(), Ordering::Release);
    }
}

impl<T: ?Sized + 'static> Default for Class<T> {
    fn default() -> Self {
        Self::new()
    }
}
