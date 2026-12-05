//! Wait queues: how a task sleeps until something happens.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::time::Duration;

use super::task::Task;
use crate::runtime::timer;
use crate::util::sync::IrqSpinLock;

/// A set of tasks waiting for a condition that some other code makes true.
///
/// The waiting side and the signaling side must agree on the condition
/// through some other means (an atomic, a lock-protected value): the queue
/// only holds the sleepers. The protocol that makes this race-free:
///
/// * the **waiter** passes the condition to [`wait_until`](Self::wait_until);
/// * the **signaler** makes the condition true *first*, then calls
///   [`notify_one`](Self::notify_one) or [`notify_all`](Self::notify_all).
pub struct WaitQueue {
    pub(super) waiters: IrqSpinLock<VecDeque<Arc<Task>>>,
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self { waiters: IrqSpinLock::new(VecDeque::new()) }
    }

    /// Sleeps until `condition` returns true. `condition` runs with the queue's lock held and interrupts masked
    pub fn wait_until(&self, mut condition: impl FnMut() -> bool) {
        wait_core(Some(self), None, &mut condition);
    }

    /// Like [`wait_until`](Self::wait_until), but gives up after `timeout`
    /// (forever if `None`). Returns whether the condition was met; a
    /// condition that became true just as the time ran out counts as met.
    pub fn wait_until_timeout(&self, timeout: Option<Duration>, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = timeout.map(|timeout| timer::now_ns().saturating_add(duration_ns(timeout)));
        wait_core(Some(self), deadline, &mut condition)
    }

    /// Wakes the task that has waited longest. Returns whether there was one
    /// to wake.
    pub fn notify_one(&self) -> bool {
        let woke = {
            let mut waiters = self.waiters.lock();
            // A task can still be listed after something else woke it waking it is a no-op, so move on
            // to the next.
            loop {
                match waiters.pop_front() {
                    Some(task) if super::wake(&task) => break true,
                    Some(_) => {}
                    None => break false,
                }
            }
        };
        // The lock is gone, so a task that was just woken can run right now
        // instead of at the next tick.
        super::preempt_point();
        woke
    }

    /// Wakes every waiting task. Returns how many were woken.
    pub fn notify_all(&self) -> usize {
        let mut woken = 0;
        {
            let mut waiters = self.waiters.lock();
            while let Some(task) = waiters.pop_front() {
                if super::wake(&task) {
                    woken += 1;
                }
            }
        }
        super::preempt_point();
        woken
    }

    /// Takes `task` out of the queue if it is in it.
    fn remove(&self, task: &Arc<Task>) {
        let mut waiters = self.waiters.lock();
        if let Some(index) = waiters.iter().position(|queued| Arc::ptr_eq(queued, task)) {
            waiters.remove(index);
        }
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Sleeps until `condition` holds or `deadline` (an absolute `timer::now_ns` time) passes; returns whether the
/// condition held. With no `queue` nothing can signal, so it is a plain sleep
/// (`condition` should be `|| false`).
pub(super) fn wait_core(queue: Option<&WaitQueue>, deadline: Option<u64>, condition: &mut dyn FnMut() -> bool) -> bool {
    if !super::can_block() {
        return poll(deadline, condition);
    }

    let task = super::current();
    let mut timeout_timer: Option<timer::TimerHandle> = None;
    // The timer service refused (table full): wake ourselves by yielding.
    let mut polling = false;

    let satisfied = loop {
        super::preempt_disable();

        // Announce that we are about to sleep, then check the condition, both
        // under the queue's lock. A notify that happens after the check finds
        // us in the queue; one that happened before is seen by the check.
        let met = {
            let mut waiters = queue.map(|queue| queue.waiters.lock());
            task.set_blocking();
            if condition() {
                task.set_running();
                true
            } else {
                if let Some(waiters) = waiters.as_mut() {
                    // Still queued from an earlier lap if the wake-up was a timeout or spurious.
                    if !waiters.iter().any(|queued| Arc::ptr_eq(queued, &task)) {
                        waiters.push_back(Arc::clone(&task));
                    }
                }
                false
            }
        };
        if met {
            super::preempt_enable();
            break true;
        }

        if let Some(deadline) = deadline {
            // After `set_blocking`, so a timer that fires from here on finds
            // us announced; and a timer cannot have fired yet if this says
            // there is time left, because it never fires early.
            let now = timer::now_ns();
            if now >= deadline {
                task.set_running();
                super::preempt_enable();
                break false;
            }
            if timeout_timer.is_none() && !polling {
                let sleeper = Arc::clone(&task);
                match timer::after(Duration::from_nanos(deadline - now), move || {
                    super::wake(&sleeper);
                }) {
                    Ok(handle) => timeout_timer = Some(handle),
                    Err(_) => polling = true,
                }
            }
        }

        if polling {
            task.set_running();
            super::preempt_enable();
            super::yield_now();
        } else {
            // Everything is registered: being switched away from is now just
            // what we want, so this may sleep right here if a switch was due.
            super::preempt_enable();
            // Sleeps unless a wake-up got in since `set_blocking`.
            super::schedule();
        }
    };

    if let Some(handle) = timeout_timer {
        // Drops the timer's reference to us. If it already fired, this does nothing.
        timer::cancel(handle);
    }
    if let Some(queue) = queue {
        queue.remove(&task);
    }
    satisfied
}

/// The fallback where sleeping is impossible.
fn poll(deadline: Option<u64>, condition: &mut dyn FnMut() -> bool) -> bool {
    loop {
        if condition() {
            return true;
        }
        if deadline.is_some_and(|deadline| timer::now_ns() >= deadline) {
            return false;
        }
        core::hint::spin_loop();
    }
}
