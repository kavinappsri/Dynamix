//! Kernel tasks.

use crate::mem::stack::KernelStack;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::wait::WaitQueue;
use dx_arch::arch;

/// Task identifier. IDs are never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub(super) u64);

impl TaskId {
    /// ID of the boot task.
    pub const BOOT: TaskId = TaskId(1);

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A task's current state, stored in [`Task::state`].
///
/// ```text
///            spawn / wake                 picked
///   BLOCKED ─────────────▶ READY ─────────────────▶ RUNNING
///      ▲                     ▲                          │
///      │ schedule()          │ preempted / yield        │ set_blocking()
///      │ commits             └──────────────────────────┤
///   BLOCKING ◀──────────────────────────────────────────┘
///      │ wake() before schedule() commits: back to RUNNING, never sleeps
///      ▼
///    (RUNNING)            RUNNING ──▶ DEAD (exit)
/// ```
///
pub(super) mod state {
    /// Running on a CPU, not waiting.
    pub const RUNNING: u8 = 0;
    /// In a run queue, waiting for a CPU.
    pub const READY: u8 = 1;
    /// Will sleep at its next `schedule()` unless woken.
    pub const BLOCKING: u8 = 2;
    /// Off every CPU and run queue, waiting for `wake`.
    pub const BLOCKED: u8 = 3;
    /// Finished; its stack is freed after the CPU leaves it and the last handle drops.
    pub const DEAD: u8 = 4;
}

/// Why a task could not be created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// [`super::init`] has not run.
    NotInitialized,
    /// Not enough memory for the task's stack.
    OutOfMemory,
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpawnError::NotInitialized => f.write_str("the scheduler is not initialized"),
            SpawnError::OutOfMemory => f.write_str("out of memory for the task's stack"),
        }
    }
}

/// A schedulable kernel thread.
pub struct Task {
    id: TaskId,
    name: String,
    pub(super) state: AtomicU8,
    /// Set while running or switching CPUs; prevents a `READY` task from starting elsewhere.
    pub(super) on_cpu: AtomicBool,
    pub(super) is_idle: bool,
    /// Resume stack pointer, valid only while off-CPU.
    pub(super) saved_sp: UnsafeCell<usize>,
    /// Entry closure, taken on first run.
    entry: UnsafeCell<Option<Box<dyn FnOnce() + Send>>>,
    /// `None` for the boot context.
    _stack: Option<KernelStack>,
    /// Allowed CPUs, one bit per CPU.
    pub(super) affinity: AtomicU64,
    /// Last CPU, preferred on wake-up.
    pub(super) last_cpu: AtomicU32,
    /// Runtime in nanoseconds.
    pub(super) runtime_ns: AtomicU64,
    /// Notifies waiters when the task finishes.
    pub(super) exited: WaitQueue,
}

// SAFETY: only the CPU running or switching this task accesses its cells;
// A `KernelStack` is owned by its task alone.
unsafe impl Send for Task {}
unsafe impl Sync for Task {}

impl Task {
    /// Creates a task that runs `entry` on a new stack of `stack_size` bytes.
    pub(super) fn new(
        id: TaskId,
        name: &str,
        stack_size: usize,
        is_idle: bool,
        entry: Box<dyn FnOnce() + Send>,
    ) -> Result<Arc<Task>, SpawnError> {
        let stack = KernelStack::new(stack_size).ok_or(SpawnError::OutOfMemory)?;
        // SAFETY: the fresh stack is writable and fits a context frame.
        let sp = unsafe { arch::context::init_stack(stack.top(), super::task_start) };
        Ok(Arc::new(Task {
            id,
            name: String::from(name),
            state: AtomicU8::new(state::READY),
            on_cpu: AtomicBool::new(false),
            is_idle,
            saved_sp: UnsafeCell::new(sp),
            entry: UnsafeCell::new(Some(entry)),
            _stack: Some(stack),
            affinity: AtomicU64::new(u64::MAX),
            last_cpu: AtomicU32::new(0),
            runtime_ns: AtomicU64::new(0),
            exited: WaitQueue::new(),
        }))
    }

    /// Adopts the current context and its stack as a task.
    pub(super) fn adopt_running(id: TaskId, name: &str) -> Arc<Task> {
        Self::adopt(id, name, false)
    }

    /// Aopts the current context as the CPU's idle task.
    pub(super) fn adopt_idle(id: TaskId, name: &str) -> Arc<Task> {
        Self::adopt(id, name, true)
    }

    fn adopt(id: TaskId, name: &str, is_idle: bool) -> Arc<Task> {
        Arc::new(Task {
            id,
            name: String::from(name),
            state: AtomicU8::new(state::RUNNING),
            on_cpu: AtomicBool::new(true),
            is_idle,
            saved_sp: UnsafeCell::new(0),
            entry: UnsafeCell::new(None),
            _stack: None,
            affinity: AtomicU64::new(u64::MAX),
            last_cpu: AtomicU32::new(0),
            runtime_ns: AtomicU64::new(0),
            exited: WaitQueue::new(),
        })
    }

    pub fn id(&self) -> TaskId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the task has finished.
    pub fn is_dead(&self) -> bool {
        self.state.load(Ordering::Acquire) == state::DEAD
    }

    /// Task state for diagnostics.
    pub fn state_name(&self) -> &'static str {
        match self.state.load(Ordering::Acquire) {
            state::RUNNING => "running",
            state::READY => "ready",
            state::BLOCKING => "blocking",
            state::BLOCKED => "blocked",
            _ => "dead",
        }
    }

    /// Runtime in nanoseconds, updated on switch-out.
    pub fn runtime_ns(&self) -> u64 {
        self.runtime_ns.load(Ordering::Relaxed)
    }

    /// Takes the task's entry closure.
    ///
    /// # Safety
    /// Call only from the task itself, once, when it first runs.
    pub(super) unsafe fn take_entry(&self) -> Option<Box<dyn FnOnce() + Send>> {
        // SAFETY: the caller is the task itself, the only code that accesses `entry`.
        unsafe { (*self.entry.get()).take() }
    }

    /// Marks the task as about to sleep.
    pub(super) fn set_blocking(&self) {
        self.state.store(state::BLOCKING, Ordering::SeqCst);
    }

    /// Marks the task as running.
    pub(super) fn set_running(&self) {
        self.state.store(state::RUNNING, Ordering::SeqCst);
    }
}

/// Waits for a task to finish. Dropping it detaches the task.
pub struct JoinHandle {
    pub(super) task: Arc<Task>,
}

impl JoinHandle {
    pub fn id(&self) -> TaskId {
        self.task.id
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_dead()
    }

    /// Returns the task for diagnostics.
    pub fn task(&self) -> &Task {
        &self.task
    }

    /// Blocks until the task has finished.
    pub fn join(self) {
        let task = &self.task;
        task.exited.wait_until(|| task.is_dead());
    }
}
