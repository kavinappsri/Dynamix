//! Deferred work queue.
//!
//! Interrupt handlers (and anything else that must not do real work where it
//! is) queue a closure here; the kernel's main loop runs it later with
//! [`run_pending`].

use alloc::boxed::Box;

use crate::util::error::impl_error;
use crate::util::sync::IrqSpinLock;

/// How many items can be waiting at once.
pub const CAPACITY: usize = 64;

/// One queued piece of work.
type Job = Box<dyn FnOnce() + Send + 'static>;

/// Why [`submit`] refused an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkError {
    /// [`CAPACITY`] items are already waiting; the new one was dropped.
    Full,
}

impl_error!(WorkError {
    Self::Full => "the work queue is full",
});

/// Counters for diagnostics; see [`stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkStats {
    /// Items waiting right now.
    pub pending: usize,
    /// The most items that were ever waiting at once.
    pub high_water: usize,
    /// Items accepted since boot.
    pub submitted: u64,
    /// Items that have finished running since boot.
    pub completed: u64,
    /// Items refused because the queue was full.
    pub rejected: u64,
}

struct Queue {
    items: [Option<Job>; CAPACITY],
    head: usize,
    len: usize,
    high_water: usize,
    submitted: u64,
    completed: u64,
    rejected: u64,
}

impl Queue {
    const fn new() -> Self {
        Self {
            items: [const { None }; CAPACITY],
            head: 0,
            len: 0,
            high_water: 0,
            submitted: 0,
            completed: 0,
            rejected: 0,
        }
    }
}

static QUEUE: IrqSpinLock<Queue> = IrqSpinLock::new(Queue::new());

/// Queues `job` to be run by a later [`run_pending`].
///
/// Callable from interrupt handlers. It allocates (the heap masks interrupts,
/// so that is safe there), and when the queue is full the job is dropped
/// unrun and [`WorkError::Full`] returned.
pub fn submit(job: impl FnOnce() + Send + 'static) -> Result<(), WorkError> {
    // Allocate before taking the lock.
    let job: Job = Box::new(job);
    let mut queue = QUEUE.lock();
    if queue.len == CAPACITY {
        queue.rejected += 1;
        // The job's destructor runs outside the lock.
        drop(queue);
        drop(job);
        return Err(WorkError::Full);
    }
    let slot = (queue.head + queue.len) % CAPACITY;
    queue.items[slot] = Some(job);
    queue.len += 1;
    queue.submitted += 1;
    if queue.len > queue.high_water {
        queue.high_water = queue.len;
    }
    Ok(())
}

fn take_next() -> Option<Job> {
    let mut queue = QUEUE.lock();
    if queue.len == 0 {
        return None;
    }
    let head = queue.head;
    let job = queue.items[head].take();
    queue.head = (head + 1) % CAPACITY;
    queue.len -= 1;
    job
}

/// Runs the items that were waiting when this was called, oldest first, and
/// returns how many ran.
pub fn run_pending() -> usize {
    let budget = pending();
    let mut ran = 0;
    while ran < budget {
        let Some(job) = take_next() else { break };
        job();
        QUEUE.lock().completed += 1;
        ran += 1;
    }
    ran
}

/// How many items are waiting. An item that is running right now is not counted.
pub fn pending() -> usize {
    QUEUE.lock().len
}

/// A snapshot of the queue's counters.
pub fn stats() -> WorkStats {
    let queue = QUEUE.lock();
    WorkStats {
        pending: queue.len,
        high_water: queue.high_water,
        submitted: queue.submitted,
        completed: queue.completed,
        rejected: queue.rejected,
    }
}
