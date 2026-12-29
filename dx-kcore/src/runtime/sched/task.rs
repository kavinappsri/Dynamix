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
use dx_base::util::error::impl_error;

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

/// A task's current state.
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
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskState {
    /// Running on a CPU, not waiting.
    Running,
    /// In a run queue, waiting for a CPU.
    Ready,
    /// Will sleep at its next `schedule()` unless woken.
    Blocking,
    /// Off every CPU and run queue, waiting for `wake`.
    Blocked,
    /// Finished; its stack is freed after the CPU leaves it and the last handle drops.
    Dead,
}

/// A [`TaskState`] that other CPUs may read and change.
pub(super) struct AtomicTaskState(AtomicU8);

impl AtomicTaskState {
    fn new(state: TaskState) -> Self {
        Self(AtomicU8::new(state as u8))
    }

    pub(super) fn load(&self, order: Ordering) -> TaskState {
        match self.0.load(order) {
            0 => TaskState::Running,
            1 => TaskState::Ready,
            2 => TaskState::Blocking,
            3 => TaskState::Blocked,
            _ => TaskState::Dead,
        }
    }

    pub(super) fn store(&self, state: TaskState, order: Ordering) {
        self.0.store(state as u8, order);
    }

    /// Moves from `from` to `to`; returns `false` if the state was not `from`.
    pub(super) fn transition(&self, from: TaskState, to: TaskState) -> bool {
        self.0.compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

/// Why a task could not be created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// [`super::init`] has not run.
    NotInitialized,
    /// Not enough memory for the task's stack.
    OutOfMemory,
}

impl_error!(SpawnError {
    Self::NotInitialized => "the scheduler is not initialized",
    Self::OutOfMemory => "out of memory for the task's stack",
});

/// A schedulable kernel thread.
pub struct Task {
    id: TaskId,
    name: String,
    pub(super) state: AtomicTaskState,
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
            state: AtomicTaskState::new(TaskState::Ready),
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
            state: AtomicTaskState::new(TaskState::Running),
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
        self.state.load(Ordering::Acquire) == TaskState::Dead
    }

    /// Task state for diagnostics.
    pub fn state_name(&self) -> &'static str {
        match self.state.load(Ordering::Acquire) {
            TaskState::Running => "running",
            TaskState::Ready => "ready",
            TaskState::Blocking => "blocking",
            TaskState::Blocked => "blocked",
            TaskState::Dead => "dead",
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
        self.state.store(TaskState::Blocking, Ordering::SeqCst);
    }

    /// Marks the task as running.
    pub(super) fn set_running(&self) {
        self.state.store(TaskState::Running, Ordering::SeqCst);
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
