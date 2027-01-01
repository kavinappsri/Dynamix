//! Mutual Exclusion Lock

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

use super::WaitQueue;

/// Similar to spinlock, but caller will sleep instead of spinning.
///
/// Do not call with a spinlock held, or under interrupt handler, it will deadlock.
/// Use [`try_lock`](Self::try_lock) there.
pub struct Mutex<T: ?Sized> {
    locked: AtomicBool,
    waiters: WaitQueue,
    value: UnsafeCell<T>,
}

// SAFETY: the lock gives one task at a time access to the value, so sharing the
// mutex only ever moves that access between tasks.
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self { locked: AtomicBool::new(false), waiters: WaitQueue::new(), value: UnsafeCell::new(value) }
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Sleeps until the lock is free, then takes it.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        // The uncontended case leaves the wait queue alone.
        if !self.acquire() {
            self.waiters.wait_until(|| self.acquire());
        }
        MutexGuard { mutex: self, _value: PhantomData }
    }

    /// Takes the lock if it is free right now.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        // Lazily: a guard unlocks when dropped, so none may exist unless the
        // lock was taken.
        self.acquire().then(|| MutexGuard { mutex: self, _value: PhantomData })
    }

    fn acquire(&self) -> bool {
        !self.locked.swap(true, Ordering::Acquire)
    }
}

/// Access to the value of a locked [`Mutex`]; dropping it unlocks.
#[must_use = "the mutex unlocks as soon as the guard is dropped"]
pub struct MutexGuard<'a, T: ?Sized> {
    mutex: &'a Mutex<T>,
    /// Makes the guard `Sync` only if `T` is.
    _value: PhantomData<&'a mut T>,
}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard holds the lock, and is borrowed mutably.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.locked.store(false, Ordering::Release);
        self.mutex.waiters.notify_one();
    }
}
