//! Small synchronization primitives for statically allocated drivers.

use core::{
    cell::UnsafeCell,
    mem::MaybeUninit,
    sync::atomic::{AtomicU8, Ordering},
};

/// A value initialized once and then shared for the remainder of the boot.
pub struct StaticCell<T> {
    state: AtomicU8,
    value: UnsafeCell<MaybeUninit<T>>,
}

unsafe impl<T: Sync> Sync for StaticCell<T> {}

impl<T> StaticCell<T> {
    pub const fn uninit() -> Self {
        Self {
            state: AtomicU8::new(0),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    pub fn get_or_init(&'static self, init: impl FnOnce() -> T) -> &'static T {
        match self
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire)
        {
            Ok(_) => {
                // SAFETY: this thread exclusively transitioned the state from
                // uninitialized to initializing, so it is the sole writer.
                unsafe { (*self.value.get()).write(init()) };
                self.state.store(2, Ordering::Release);
            }
            Err(1) => {
                while self.state.load(Ordering::Acquire) == 1 {
                    core::hint::spin_loop();
                }
            }
            Err(2) => {}
            Err(_) => unreachable!(),
        }

        // SAFETY: state 2 is stored after the value is written. Acquire loads
        // above synchronize competing initializers before this reference forms.
        unsafe { (&*self.value.get()).assume_init_ref() }
    }

    pub fn get(&'static self) -> Option<&'static T> {
        if self.state.load(Ordering::Acquire) == 2 {
            // SAFETY: state 2 is published only after the value is initialized.
            Some(unsafe { (&*self.value.get()).assume_init_ref() })
        } else {
            None
        }
    }
}

/// A minimal spinlock.
///
/// It does not mask interrupts: locking it in code that an interrupt handler
/// can also reach, on the same core, deadlocks. Use [`IrqSpinLock`] for any
/// lock an interrupt handler may take.
///
/// It does disable preemption while held. The scheduler can otherwise switch
/// away from the holder (on a timer tick) to a task that then spins on the
/// lock for good. A task must therefore never block while holding one.
pub struct SpinLock<T> {
    locked: AtomicU8,
    value: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicU8::new(0),
            value: UnsafeCell::new(value),
        }
    }

    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        // Before spinning, not after: a task preempted while it spins would
        // otherwise come back holding the lock with preemption still on.
        crate::runtime::sched::preempt_disable();
        self.lock_raw(true)
    }

    /// Takes the lock if it is free right now, without waiting.
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        crate::runtime::sched::preempt_disable();
        let taken = self
            .locked
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        if taken {
            Some(SpinLockGuard { lock: self, preempt: true })
        } else {
            crate::runtime::sched::preempt_enable();
            None
        }
    }

    /// Spins for the lock. `preempt` says the guard has to re-enable
    /// preemption when it drops (the caller already disabled it); an
    /// [`IrqSpinLock`] passes `false` because masked interrupts already keep
    /// the scheduler out.
    fn lock_raw(&self, preempt: bool) -> SpinLockGuard<'_, T> {
        while self
            .locked
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err() {
            while self.locked.load(Ordering::Relaxed) != 0 {
                core::hint::spin_loop();
            }
        }
        SpinLockGuard { lock: self, preempt }
    }

    /// [`try_lock`](Self::try_lock) without the preemption accounting.
    fn try_lock_raw(&self) -> Option<SpinLockGuard<'_, T>> {
        self.locked
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| SpinLockGuard { lock: self, preempt: false })
    }
}

pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    preempt: bool,
}

impl<'a, T> core::ops::Deref for SpinLockGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: holding the gaurd means we hold
        // the lock, so we get access to the value
        unsafe { &*self.lock.value.get() }
    }
}

impl<'a, T> core::ops::DerefMut for SpinLockGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<'a, T> Drop for SpinLockGuard<'a, T> {
    fn drop(&mut self) {
        self.lock.locked.store(0, Ordering::Release);
        if self.preempt {
            // After the unlock, so a reschedule that happens right here does
            // not carry the lock into another task.
            crate::runtime::sched::preempt_enable();
        }
    }
}

pub struct IrqSpinLock<T> {
    inner: SpinLock<T>,
}

impl<T> IrqSpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self { inner: SpinLock::new(value) }
    }

    /// Masks interrupts, then takes the lock. The previous interrupt state is
    /// restored when the guard drops.
    pub fn lock(&self) -> IrqSpinLockGuard<'_, T> {
        let state = crate::arch::cpu::irq_save();
        IrqSpinLockGuard {
            guard: core::mem::ManuallyDrop::new(self.inner.lock_raw(false)),
            state,
        }
    }

    /// Like [`lock`](Self::lock), but gives up if the lock is taken.
    pub fn try_lock(&self) -> Option<IrqSpinLockGuard<'_, T>> {
        let state = crate::arch::cpu::irq_save();
        match self.inner.try_lock_raw() {
            Some(guard) => Some(IrqSpinLockGuard { guard: core::mem::ManuallyDrop::new(guard), state }),
            None => {
                crate::arch::cpu::irq_restore(state);
                None
            }
        }
    }
}

pub struct IrqSpinLockGuard<'a, T> {
    guard: core::mem::ManuallyDrop<SpinLockGuard<'a, T>>,
    state: crate::arch::cpu::IrqState,
}

impl<'a, T> core::ops::Deref for IrqSpinLockGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<'a, T> core::ops::DerefMut for IrqSpinLockGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<'a, T> Drop for IrqSpinLockGuard<'a, T> {
    fn drop(&mut self) {
        // SAFETY: dropped exactly once, here.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.guard) };
        crate::arch::cpu::irq_restore(self.state);
    }
}
