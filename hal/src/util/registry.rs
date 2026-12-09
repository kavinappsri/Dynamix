//! Append-only lists

use alloc::boxed::Box;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::device::Device;

struct Node<T: 'static> {
    value: T,
    next: AtomicPtr<Node<T>>,
}

/// An append-only list
pub struct AppendList<T: 'static> {
    head: AtomicPtr<Node<T>>,
}

impl<T: 'static> AppendList<T> {
    pub const fn new() -> Self {
        Self { head: AtomicPtr::new(ptr::null_mut()) }
    }

    /// Appends `value` and returns a `'static` reference to it.
    pub fn push(&self, value: T) -> &'static T {
        let node = Box::into_raw(Box::new(Node { value, next: AtomicPtr::new(ptr::null_mut()) }));

        let mut link = &self.head;
        loop {
            match link.compare_exchange(ptr::null_mut(), node, Ordering::AcqRel, Ordering::Acquire) {
                // SAFETY: `node` was leaked above and is never freed.
                Ok(_) => return unsafe { &(*node).value },
                // SAFETY: a non-null link points to a leaked node.
                Err(existing) => link = unsafe { &(*existing).next },
            }
        }
    }

    pub fn iter(&self) -> Iter<T> {
        Iter { next: self.head.load(Ordering::Acquire) }
    }

    pub fn first(&self) -> Option<&'static T> {
        self.iter().next()
    }

    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire).is_null()
    }
}

impl<T: 'static> Default for AppendList<T> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Iter<T: 'static> {
    next: *mut Node<T>,
}

impl<T: 'static> Iterator for Iter<T> {
    type Item = &'static T;

    fn next(&mut self) -> Option<&'static T> {
        if self.next.is_null() {
            return None;
        }
        // SAFETY: a non-null link points to a leaked, fully initialized node.
        let node = unsafe { &*self.next };
        self.next = node.next.load(Ordering::Acquire);
        Some(&node.value)
    }
}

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

    pub fn register(&self, device: &'static Device, handle: &'static T) {
        self.list.push(Entry { device, handle });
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
