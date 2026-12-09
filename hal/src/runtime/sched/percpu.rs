//! Per-CPU scheduler state.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64};

use super::task::Task;
use crate::arch;
use crate::runtime::timer::TimerHandle;
use crate::util::sync::IrqSpinLock;

/// Maximum schedulable CPUs; affinity masks use `u64`s.
pub const MAX_CPUS: usize = 32;

pub(super) struct RunQueue {
    /// Ready tasks. Capacity covers all existing tasks, so wake-ups do not allocate.
    pub ready: VecDeque<Arc<Task>>,
    /// Running task; keeps it alive. `None` before setup.
    pub running: Option<Arc<Task>>,
    /// Runs when the ready queue is empty.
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
    /// Architecture anchor; must remain first for `set_percpu_base`.
    arch_anchor: UnsafeCell<usize>,
    pub id: AtomicU32,
    pub online: AtomicBool,
    /// Non-zero: this CPU's task must not be switched away from, except by
    /// blocking on purpose (which is forbidden while it is non-zero).
    pub preempt_count: AtomicU32,
    pub irq_depth: AtomicU32,
    /// Reschedule at interrupt exit or outermost `preempt_enable`.
    pub need_resched: AtomicBool,
    /// The running task. Dereference only while it is `rq.running`.
    pub current: AtomicPtr<Task>,
    /// `rq.ready.len()`, readable without the lock.
    pub nr_ready: AtomicU32,
    pub slice_start_ns: AtomicU64,
    /// Slice timer is armed only while another task is waiting.
    pub slice_armed: AtomicBool,
    /// Pending slice timer; accessed only by this CPU with interrupts masked.
    pub slice_timer: UnsafeCell<Option<TimerHandle>>,
    /// Task just switched out, held until `finish_switch` releases it.
    pub switched_from: UnsafeCell<Option<Arc<Task>>>,
    pub rq: IrqSpinLock<RunQueue>,
}

// SAFETY: only the owning CPU accesses these cells, with interrupts masked.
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

/// Returns this CPU's scheduler state.
#[inline]
pub(super) fn this_cpu() -> &'static PerCpu {
    // SAFETY: `install` sets this register before scheduler code runs.
    unsafe { &*(arch::cpu::percpu_base() as *const PerCpu) }
}

/// Installs `CPUS[id]` as this CPU's scheduler state.
///
/// # Safety
/// Call once on each CPU before scheduler code runs there.
pub(super) unsafe fn install(id: usize) -> &'static PerCpu {
    let cpu = &CPUS[id];
    cpu.id.store(id as u32, core::sync::atomic::Ordering::Relaxed);
    // SAFETY: `cpu` is static and its first field has the block's address.
    unsafe { arch::cpu::set_percpu_base(cpu.arch_anchor.get() as usize) };
    cpu
}
