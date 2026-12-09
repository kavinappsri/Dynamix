//! Deferred work for interrupt handlers and other callers.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::runtime::sched::{self, SpawnError, WaitQueue};
use crate::util::error::impl_error;
use crate::util::sync::IrqSpinLock;

pub const CAPACITY: usize = 64;

/// Worker stack size for recursive ACPI evaluation and interrupt handling.
const WORKER_STACK_SIZE: usize = 128 * 1024;

static AVAILABLE: WaitQueue = WaitQueue::new();
static DRAINED: WaitQueue = WaitQueue::new();
static WORKER: AtomicU64 = AtomicU64::new(0);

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

/// Work-queue counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkStats {
    /// Items waiting right now.
    pub pending: usize,
    /// Largest number of items that were waiting at once.
    pub high_water: usize,
    /// Items accepted since boot.
    pub submitted: u64,
    /// Items completed since boot.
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

/// Queues `job` for the worker or [`run_pending`]. May be called from interrupt
/// handlers; returns [`WorkError::Full`] and drops the job if the queue is full.
pub fn submit(job: impl FnOnce() + Send + 'static) -> Result<(), WorkError> {
    // Allocate before taking the lock.
    let job: Job = Box::new(job);
    {
        let mut queue = QUEUE.lock();
        if queue.len == CAPACITY {
            queue.rejected += 1;
            // Drop the job outside the lock.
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
    // Notify after unlocking; the worker checks the queue after waking.
    AVAILABLE.notify_one();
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
    queue.running += 1;
    job
}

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

/// Starts the worker task after [`sched::init`]. It runs when the scheduler starts.
pub fn start_worker() -> Result<(), SpawnError> {
    let worker = sched::spawn_with_stack("kworker", WORKER_STACK_SIZE, worker_main)?;
    WORKER.store(worker.id().as_u64(), Ordering::Release);
    Ok(())
}

fn worker_main() {
    loop {
        // `submit` releases the queue lock before notifying, preserving lock order.
        AVAILABLE.wait_until(|| QUEUE.lock().len > 0);
        while let Some(job) = take_next() {
            job();
            finish();
        }
    }
}

fn on_worker() -> bool {
    let worker = WORKER.load(Ordering::Acquire);
    worker != 0 && sched::current_id().is_some_and(|id| id.as_u64() == worker)
}

/// Runs waiting items oldest-first in the caller's context. Returns the count.
///
/// Jobs may overlap worker jobs; use before the worker starts when that matters.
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

/// Waits for queued and running work when possible; otherwise runs queued jobs
/// locally.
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

/// Returns the number of queued items, excluding running work.
pub fn pending() -> usize {
    QUEUE.lock().len
}

/// Returns queue statistics.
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
