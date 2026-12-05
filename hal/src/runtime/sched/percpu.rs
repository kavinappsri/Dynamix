//! Per-CPU scheduler state.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64};

use super::task::Task;
use crate::arch;
use crate::runtime::timer::TimerHandle;
use crate::util::sync::IrqSpinLock;

/// The most CPUs the kernel can schedule on. Affinity masks are a `u64`, so
/// this cannot grow past 64 without changing them.
pub const MAX_CPUS: usize = 32;

/// A CPU's tasks.
pub(super) struct RunQueue {
    /// Waiting for the CPU, in the order they will run.
    ///
    /// The queue's capacity is kept at or above the number of tasks that
    /// exist, so that waking a task, never has to allocate.
    pub ready: VecDeque<Arc<Task>>,
    /// The task on the CPU; keeps it alive. `None` before the CPU is set up.
    pub running: Option<Arc<Task>>,
    /// Runs when `ready` is empty
    pub idle: Option<Arc<Task>>,
}

impl RunQueue {
    const fn new() -> Self {
        Self { ready: VecDeque::new(), running: None, idle: None }
    }

    /// Makes room for `tasks` entries without allocating later.
    pub fn reserve_for(&mut self, tasks: usize) {
        let len = self.ready.len();
        if self.ready.capacity() < tasks {
            self.ready.reserve(tasks - len);
        }
    }
}

#[repr(C)]
pub(super) struct PerCpu {
    /// Reserved for the architecture (`arch::cpu::set_percpu_base` keeps a
    /// self pointer here). Must stay the first field.
    arch_anchor: UnsafeCell<usize>,
    pub id: AtomicU32,
    pub online: AtomicBool,
    /// Non-zero: this CPU's task must not be switched away from, except by
    /// blocking on purpose (which is forbidden while it is non-zero).
    pub preempt_count: AtomicU32,
    /// How many interrupt handlers are running on this CPU 
    pub irq_depth: AtomicU32,
    /// Somebody wants this CPU to pick a task again at the next chance:
    /// interrupt exit, or the end of the outermost `preempt_enable`.
    pub need_resched: AtomicBool,
    /// The running task. Only valid to dereference while it is `rq.running`.
    pub current: AtomicPtr<Task>,
    /// `rq.ready.len()`, readable without the lock.
    pub nr_ready: AtomicU32,
    /// When the running task got the CPU.
    pub slice_start_ns: AtomicU64,
    /// A one-shot timer is pending that will end the running task's turn.
    /// Armed only while another task is waiting for this CPU (see
    /// `arm_slice_timer`); an idle CPU, or one running a single task, has none.
    pub slice_armed: AtomicBool,
    /// The pending slice timer's handle. Only this CPU touches it, with
    /// interrupts masked.
    pub slice_timer: UnsafeCell<Option<TimerHandle>>,
    /// Handed from the task that switches away to the one that starts: the
    /// task that was just switched out, for `finish_switch` to release.
    /// Interrupts are masked from the write to the read.
    pub switched_from: UnsafeCell<Option<Arc<Task>>>,
    pub rq: IrqSpinLock<RunQueue>,
}

// SAFETY: see the module documentation; the `UnsafeCell`s are only accessed
// by the owning CPU with interrupts masked.
unsafe impl Sync for PerCpu {}

impl PerCpu {
    const fn new() -> Self {
        Self {
            arch_anchor: UnsafeCell::new(0),
            id: AtomicU32::new(0),
            online: AtomicBool::new(false),
            preempt_count: AtomicU32::new(0),
            irq_depth: AtomicU32::new(0),
            need_resched: AtomicBool::new(false),
            current: AtomicPtr::new(core::ptr::null_mut()),
            nr_ready: AtomicU32::new(0),
            slice_start_ns: AtomicU64::new(0),
            slice_armed: AtomicBool::new(false),
            slice_timer: UnsafeCell::new(None),
            switched_from: UnsafeCell::new(None),
            rq: IrqSpinLock::new(RunQueue::new()),
        }
    }
}

pub(super) static CPUS: [PerCpu; MAX_CPUS] = [const { PerCpu::new() }; MAX_CPUS];

/// The block of the CPU this code is running on.
#[inline]
pub(super) fn this_cpu() -> &'static PerCpu {
    // SAFETY: `install` made the register point at an element of `CPUS` on
    // every CPU that runs scheduler code.
    unsafe { &*(arch::cpu::percpu_base() as *const PerCpu) }
}

/// Makes `CPUS[id]` the block of the CPU running this.
///
/// # Safety
/// Once per CPU, on that CPU, before it runs any other scheduler code.
pub(super) unsafe fn install(id: usize) -> &'static PerCpu {
    let cpu = &CPUS[id];
    cpu.id.store(id as u32, core::sync::atomic::Ordering::Relaxed);
    // SAFETY: `cpu` is a static, so it lives forever; the anchor is its first
    // field, so it is aligned and the address is the block's address.
    unsafe { arch::cpu::set_percpu_base(cpu.arch_anchor.get() as usize) };
    cpu
}
