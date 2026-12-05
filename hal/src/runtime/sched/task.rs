//! Tasks: the unit the scheduler runs.

use alloc::alloc::{alloc, dealloc, Layout};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::wait::WaitQueue;
use crate::arch;

/// Identifies a task for as long as the kernel runs; ids are never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub(super) u64);

impl TaskId {
    /// The id of the task that was running when the scheduler started (the
    /// boot context; the kernel's main thread).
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

/// Where a task is in its life. Stored in [`Task::state`].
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
/// I spent a lot of time on this diagram pls respect it

pub(super) mod state {
    /// Running on a CPU (or was, and will keep going): not waiting for anything.
    pub const RUNNING: u8 = 0;
    /// In a run queue, waiting for a CPU.
    pub const READY: u8 = 1;
    /// Still on its CPU, but has registered to be woken and will sleep at its next `schedule()`.
    pub const BLOCKING: u8 = 2;
    /// Off every CPU and every run queue, waiting for a `wake`.
    pub const BLOCKED: u8 = 3;
    /// Finished. Its stack is freed once the CPU has left it and the last handle is gone.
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

/// Stacks are page aligned so that guard pages can be added in front of them
/// later without moving anything.
const STACK_ALIGN: usize = 4096;
/// Bytes at the bottom of every stack that hold [`CANARY`].
const CANARY_BYTES: usize = 64;
const CANARY: u64 = 0x5AFE_57AC_C0DE_D00D;

/// A task's kernel stack.
struct Stack {
    base: *mut u8,
    size: usize,
}

impl Stack {
    fn new(size: usize) -> Option<Stack> {
        let size = size.checked_next_multiple_of(STACK_ALIGN)?.max(STACK_ALIGN);
        let layout = Layout::from_size_align(size, STACK_ALIGN).ok()?;
        // SAFETY: `layout` has a non-zero size.
        let base = unsafe { alloc(layout) };
        if base.is_null() {
            return None;
        }
        let stack = Stack { base, size };
        for i in 0..CANARY_BYTES / 8 {
            // SAFETY: inside the allocation just made.
            unsafe { (base as *mut u64).add(i).write(CANARY) };
        }
        Some(stack)
    }

    fn top(&self) -> usize {
        self.base as usize + self.size
    }

    fn canary_intact(&self) -> bool {
        (0..CANARY_BYTES / 8).all(|i| {
            // SAFETY: inside the allocation; read volatile because the thing
            // that may have changed it is a stack growing into it.
            unsafe { (self.base as *const u64).add(i).read_volatile() == CANARY }
        })
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this layout, and nothing runs on
        // it any more: a task's last reference is dropped by the CPU that
        // switched away from it (see `finish_switch`).
        unsafe { dealloc(self.base, Layout::from_size_align_unchecked(self.size, STACK_ALIGN)) };
    }
}

/// A schedulable thread of execution inside the kernel.
pub struct Task {
    id: TaskId,
    name: String,
    pub(super) state: AtomicU8,
    /// The task's context is on a CPU right now, or a CPU has not finished
    /// switching away from it yet. A task that is `READY` but still `on_cpu`
    /// (it was woken or preempted a moment ago) must not be started on
    /// another CPU until this clears.
    pub(super) on_cpu: AtomicBool,
    pub(super) is_idle: bool,
    /// The stack pointer to resume at; only meaningful while the task is off its CPU.
    pub(super) saved_sp: UnsafeCell<usize>,
    /// Taken by the task itself when it first runs.
    entry: UnsafeCell<Option<Box<dyn FnOnce() + Send>>>,
    /// `None` for the boot context, which runs on the stack it booted with.
    stack: Option<Stack>,
    /// CPUs the task may run on, one bit per CPU.
    pub(super) affinity: AtomicU64,
    /// The CPU it last ran on, where it is preferably woken again.
    pub(super) last_cpu: AtomicU32,
    /// Nanoseconds spent running, updated whenever it is switched out.
    pub(super) runtime_ns: AtomicU64,
    /// Woken when the task finishes.
    pub(super) exited: WaitQueue,
}

// SAFETY: the `UnsafeCell`s are only touched by the CPU the task is on (or is
// being switched to/from), which the `on_cpu`/state protocol serializes; the
// raw pointer in `Stack` is an exclusively owned allocation.
unsafe impl Send for Task {}
unsafe impl Sync for Task {}

impl Task {
    /// A task that will run `entry` on a new stack of `stack_size` bytes.
    pub(super) fn new(
        id: TaskId,
        name: &str,
        stack_size: usize,
        is_idle: bool,
        entry: Box<dyn FnOnce() + Send>,
    ) -> Result<Arc<Task>, SpawnError> {
        let stack = Stack::new(stack_size).ok_or(SpawnError::OutOfMemory)?;
        // SAFETY: the stack is fresh, writable, and far bigger than the frame.
        let sp = unsafe { arch::context::init_stack(stack.top(), super::task_start) };
        Ok(Arc::new(Task {
            id,
            name: String::from(name),
            state: AtomicU8::new(state::READY),
            on_cpu: AtomicBool::new(false),
            is_idle,
            saved_sp: UnsafeCell::new(sp),
            entry: UnsafeCell::new(Some(entry)),
            stack: Some(stack),
            affinity: AtomicU64::new(u64::MAX),
            last_cpu: AtomicU32::new(0),
            runtime_ns: AtomicU64::new(0),
            exited: WaitQueue::new(),
        }))
    }

    /// The context that is running right now, made into a task. It keeps
    /// using the stack it booted with.
    pub(super) fn adopt_running(id: TaskId, name: &str) -> Arc<Task> {
        Arc::new(Task {
            id,
            name: String::from(name),
            state: AtomicU8::new(state::RUNNING),
            on_cpu: AtomicBool::new(true),
            is_idle: false,
            saved_sp: UnsafeCell::new(0),
            entry: UnsafeCell::new(None),
            stack: None,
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

    /// The task's state as a word, for diagnostics.
    pub fn state_name(&self) -> &'static str {
        match self.state.load(Ordering::Acquire) {
            state::RUNNING => "running",
            state::READY => "ready",
            state::BLOCKING => "blocking",
            state::BLOCKED => "blocked",
            _ => "dead",
        }
    }

    /// Total time the task has been running, in nanoseconds, as of the last
    /// time it was switched out.
    pub fn runtime_ns(&self) -> u64 {
        self.runtime_ns.load(Ordering::Relaxed)
    }

    /// Whether the guard bytes at the bottom of the stack are untouched.
    /// (Always true for the boot context, whose stack is not ours.)
    pub(super) fn stack_intact(&self) -> bool {
        self.stack.as_ref().is_none_or(Stack::canary_intact)
    }

    /// Hands out the closure the task starts with.
    ///
    /// # Safety
    /// Only the task itself, once, when it first runs.
    pub(super) unsafe fn take_entry(&self) -> Option<Box<dyn FnOnce() + Send>> {
        // SAFETY: the caller is the only code that can reach `entry`.
        unsafe { (*self.entry.get()).take() }
    }

    /// Announces that the task is about to sleep. See [`state`].
    pub(super) fn set_blocking(&self) {
        self.state.store(state::BLOCKING, Ordering::SeqCst);
    }

    /// Withdraws the announcement made by [`set_blocking`](Self::set_blocking).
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

    /// The task, for diagnostics.
    pub fn task(&self) -> &Task {
        &self.task
    }

    /// Blocks until the task has finished.
    pub fn join(self) {
        let task = &self.task;
        task.exited.wait_until(|| task.is_dead());
    }
}
