//! Per-CPU scheduler state.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64};

use super::task::Task;
use dx_arch::arch::percpu::CpuHeader;
use dx_arch::arch;
use crate::runtime::timer::TimerHandle;
use dx_arch::sync::IrqSpinLock;

pub use dx_base::util::irq::MAX_CPUS;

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
    /// Preemption count, IRQ depth and the reschedule flag. Must remain
    /// first: the per-CPU register points at it.
    pub hdr: CpuHeader,
    pub online: AtomicBool,
    /// Whether the idle task is running, for choosing where to place work.
    pub idle: AtomicBool,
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
            hdr: CpuHeader::new(),
            online: AtomicBool::new(false),
            idle: AtomicBool::new(false),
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
    // SAFETY: `hdr` is the first field of the `#[repr(C)]` block `cpu`, and the
    // caller runs this on the CPU that owns `CPUS[id]`.
    unsafe { arch::percpu::install(&cpu.hdr, id) };
    cpu
}
