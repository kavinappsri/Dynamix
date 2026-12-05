//! Deferred work queue.
//!
//! Interrupt handlers (and anything else that must not do real work where it
//! is) queue a closure here with [`submit`]. A worker task, started with
//! [`start_worker`], runs the closures one at a time, in the order they were
//! queued, in task context: they may block and sleep.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::runtime::sched::{self, SpawnError, WaitQueue};
use crate::util::error::impl_error;
use crate::util::sync::IrqSpinLock;

/// How many items can be waiting at once.
pub const CAPACITY: usize = 64;

/// The worker's stack. Work items evaluate ACPI methods, whose interpreter
/// recurses deeply, and an interrupt handler can run on top of it.
const WORKER_STACK_SIZE: usize = 128 * 1024;

/// The worker sleeps here while the queue is empty.
static AVAILABLE: WaitQueue = WaitQueue::new();
/// [`wait_idle`] callers sleep here until the queue has drained.
static DRAINED: WaitQueue = WaitQueue::new();
/// The worker's task id, or 0 while there is none.
static WORKER: AtomicU64 = AtomicU64::new(0);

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
    /// Items taken off the queue that have not finished yet.
    running: usize,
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
            running: 0,
            high_water: 0,
            submitted: 0,
            completed: 0,
            rejected: 0,
        }
    }
}

static QUEUE: IrqSpinLock<Queue> = IrqSpinLock::new(Queue::new());

/// Queues `job` to be run by the worker (or a later [`run_pending`]).
///
/// Callable from interrupt handlers. It allocates (the heap masks interrupts,
/// so that is safe there), and when the queue is full the job is dropped
/// unrun and [`WorkError::Full`] returned.
pub fn submit(job: impl FnOnce() + Send + 'static) -> Result<(), WorkError> {
    // Allocate before taking the lock.
    let job: Job = Box::new(job);
    {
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
    }
    // After the lock is released: the worker's wake-up check takes it.
    AVAILABLE.notify_one();
    Ok(())
}

/// Takes the oldest job and counts it as running; the caller must pass it to
/// [`finish`] once it has run.
fn take_next() -> Option<Job> {
    let mut queue = QUEUE.lock();
    if queue.len == 0 {
        return None;
    }
    let head = queue.head;
    let job = queue.items[head].take();
    queue.head = (head + 1) % CAPACITY;
    queue.len -= 1;
    queue.running += 1;
    job
}

/// Records that a job taken by [`take_next`] has run, and tells
/// [`wait_idle`] callers if that emptied the queue.
fn finish() {
    let drained = {
        let mut queue = QUEUE.lock();
        queue.running -= 1;
        queue.completed += 1;
        queue.len == 0 && queue.running == 0
    };
    if drained {
        DRAINED.notify_all();
    }
}

/// Starts the worker task. Call it once, after [`sched::init`]. Nothing runs
/// it until the scheduler starts.
pub fn start_worker() -> Result<(), SpawnError> {
    // Detached: the worker never ends.
    let worker = sched::spawn_with_stack("kworker", WORKER_STACK_SIZE, worker_main)?;
    WORKER.store(worker.id().as_u64(), Ordering::Release);
    Ok(())
}

fn worker_main() {
    loop {
        // The check runs with the wait queue's lock held (see
        // `WaitQueue::wait_until`); `submit` releases the queue's lock before
        // it notifies, so the two locks are never taken in opposite orders.
        AVAILABLE.wait_until(|| QUEUE.lock().len > 0);
        while let Some(job) = take_next() {
            job();
            finish();
        }
    }
}

/// Whether the caller is the worker task.
fn on_worker() -> bool {
    let worker = WORKER.load(Ordering::Acquire);
    worker != 0 && sched::current_id().is_some_and(|id| id.as_u64() == worker)
}

/// Runs the items that were waiting when this was called, oldest first, in
/// the caller's context, and returns how many ran.
///
/// This is for before the worker runs (early boot, self-tests). Once it does
/// the worker normally gets there first; calling this then is harmless (items
/// are handed out one at a time) but runs items outside the worker, breaking
/// the guarantee that they never overlap.
pub fn run_pending() -> usize {
    let budget = pending();
    let mut ran = 0;
    while ran < budget {
        let Some(job) = take_next() else { break };
        job();
        finish();
        ran += 1;
    }
    ran
}

/// Blocks until every queued item has run and none is running: the queue is
/// idle. (Items queued while waiting are waited for too.)
///
/// Where there is nobody to wait for, it does the work itself: before the
/// worker runs, where the caller cannot sleep, and on the worker itself,
/// which would otherwise wait forever for the item it is in the middle of.
pub fn wait_idle() {
    let worker = WORKER.load(Ordering::Acquire);
    if worker == 0 || !sched::can_block() || on_worker() {
        while pending() > 0 {
            run_pending();
        }
        return;
    }
    DRAINED.wait_until(|| {
        let queue = QUEUE.lock();
        queue.len == 0 && queue.running == 0
    });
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
