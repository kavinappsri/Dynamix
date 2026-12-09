//! Wait queues for task synchronization.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::time::Duration;

use super::task::Task;
use crate::runtime::timer;
use crate::util::sync::IrqSpinLock;

/// Tasks waiting for a condition.
///
/// Synchronize the condition separately; wait with [`wait_until`](Self::wait_until)
/// and notify only after making it true.
pub struct WaitQueue {
    pub(super) waiters: IrqSpinLock<VecDeque<Arc<Task>>>,
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self { waiters: IrqSpinLock::new(VecDeque::new()) }
    }

    /// Sleeps until `condition` is true. Runs it with the queue lock held and
    /// interrupts masked.
    pub fn wait_until(&self, mut condition: impl FnMut() -> bool) {
        wait_core(Some(self), None, &mut condition);
    }

    /// Waits until the condition is true or `timeout` expires; `None` waits
    /// indefinitely. A condition met as the timeout expires counts as met.
    pub fn wait_until_timeout(&self, timeout: Option<Duration>, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = timeout.map(|timeout| timer::now_ns().saturating_add(duration_ns(timeout)));
        wait_core(Some(self), deadline, &mut condition)
    }

    /// Wakes the longest-waiting task. Returns whether one was woken.
    pub fn notify_one(&self) -> bool {
        let woke = {
            let mut waiters = self.waiters.lock();
            // Skip tasks already woken by another event.
            loop {
                match waiters.pop_front() {
                    Some(task) if super::wake(&task) => break true,
                    Some(_) => {}
                    None => break false,
                }
            }
        };
        // Yield to the woken task now that the lock is released.
        super::preempt_point();
        woke
    }

    /// Wakes all waiters and returns the number woken.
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

    /// Removes `task` from the queue if it is present.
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

/// Sleeps until `condition` holds or the absolute `timer::now_ns` deadline
/// passes. Without a queue, this is a plain sleep.
pub(super) fn wait_core(queue: Option<&WaitQueue>, deadline: Option<u64>, condition: &mut dyn FnMut() -> bool) -> bool {
    if !super::can_block() {
        return poll(deadline, condition);
    }

    let task = super::current();
    let mut timeout_timer: Option<timer::TimerHandle> = None;
    // Poll if no timeout timer can be scheduled.
    let mut polling = false;

    let satisfied = loop {
        super::preempt_disable();

        // Mark blocking and check under the queue lock to avoid missed wake-ups.
        let met = {
            let mut waiters = queue.map(|queue| queue.waiters.lock());
            task.set_blocking();
            if condition() {
                task.set_running();
                true
            } else {
                if let Some(waiters) = waiters.as_mut() {
                    // A timeout or spurious wake-up may leave it queued.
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
            // Check after `set_blocking`; timers do not fire early.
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
            // The task is registered for wake-up before switching away.
            super::preempt_enable();
            // Sleep unless a wake-up arrived after `set_blocking`.
            super::schedule();
        }
    };

    if let Some(handle) = timeout_timer {
        // Cancel the timeout and release its task reference.
        timer::cancel(handle);
    }
    if let Some(queue) = queue {
        queue.remove(&task);
    }
    satisfied
}

/// Polls when the caller cannot sleep.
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
