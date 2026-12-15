//! Per-CPU state

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

use super::cpu;

/// The per-CPU state
#[repr(C)]
pub struct CpuHeader {
    /// Architecture anchor
    anchor: UnsafeCell<usize>,
    id: AtomicU32,
    /// Non-zero: this CPU's task must not be switched away from, except by
    /// blocking on purpose (which is forbidden while it is non-zero).
    pub preempt_count: AtomicU32,
    /// Interrupt handlers currently running on this CPU.
    pub irq_depth: AtomicU32,
    /// Reschedule at interrupt exit or when the outermost [`PreemptGuard`] drops.
    pub need_resched: AtomicBool,
}

// SAFETY: `anchor` is written only by `install` on the owning CPU, before the
// header is used; every other field is atomic.
unsafe impl Sync for CpuHeader {}

impl CpuHeader {
    pub const fn new() -> Self {
        Self {
            anchor: UnsafeCell::new(0),
            id: AtomicU32::new(0),
            preempt_count: AtomicU32::new(0),
            irq_depth: AtomicU32::new(0),
            need_resched: AtomicBool::new(false),
        }
    }

    /// The CPU number given to [`install`].
    pub fn id(&self) -> usize {
        self.id.load(Ordering::Relaxed) as usize
    }
}

impl Default for CpuHeader {
    fn default() -> Self {
        Self::new()
    }
}

/// Set once the first header is installed.
static ONLINE: AtomicBool = AtomicBool::new(false);

/// Runs when a CPU may switch tasks; set by [`set_resched_hook`].
static RESCHED_HOOK: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

/// Makes `header` this CPU's header and records `id` in it.
///
/// # Safety
/// Called once on each CPU, with that CPU's own header, before any lock is taken
/// or any other function of this module is used on it. `header` must be the
/// first field of a `#[repr(C)]` block, because the per-CPU register holds the
/// block's address.
pub unsafe fn install(header: &'static CpuHeader, id: usize) {
    header.id.store(id as u32, Ordering::Relaxed);
    // SAFETY: `header` is static and the anchor is at its start; the caller
    // guarantees this is the CPU's own header.
    unsafe { cpu::set_percpu_base(header.anchor.get() as usize) };
    ONLINE.store(true, Ordering::Release);
}

/// This CPU's header, or `None` before the first [`install`].
#[inline]
pub fn current() -> Option<&'static CpuHeader> {
    if !ONLINE.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: `install` ran on the first CPU, and the caller of `install`
    // promised that every CPU installs its own header before it gets here.
    Some(unsafe { &*(cpu::percpu_base() as *const CpuHeader) })
}

/// Registers the function that switches tasks
pub fn set_resched_hook(hook: fn()) {
    RESCHED_HOOK.store(hook as *const () as *mut (), Ordering::Release);
}

fn run_resched_hook() {
    let hook = RESCHED_HOOK.load(Ordering::Acquire);
    if !hook.is_null() {
        // SAFETY: only `set_resched_hook` stores here, and it stores a `fn()`.
        let hook = unsafe { core::mem::transmute::<*mut (), fn()>(hook) };
        hook();
    }
}

/// Raises this CPU's preemption count. Returns whether it was raised, which it
/// is not before the first [`install`].
fn disable() -> bool {
    if !ONLINE.load(Ordering::Relaxed) {
        return false;
    }
    // Mask interrupts so the task cannot move to another CPU between finding
    // this CPU's counter and raising it.
    let irq = cpu::irq_save();
    if let Some(here) = current() {
        here.preempt_count.fetch_add(1, Ordering::Relaxed);
    }
    cpu::irq_restore(irq);
    true
}

/// Undoes one [`disable`] and switches if preemption is pending.
fn enable() {
    if !ONLINE.load(Ordering::Relaxed) {
        return;
    }
    let was_enabled = cpu::irqs_enabled();
    let irq = cpu::irq_save();
    if let Some(here) = current() {
        let count = here.preempt_count.load(Ordering::Relaxed);
        // A guard only undoes what it did; this keeps a bug from wrapping the counter.
        if count != 0 {
            here.preempt_count.store(count - 1, Ordering::Relaxed);
            // Switch only if the caller was preemptible before interrupts were masked.
            if count == 1
                && was_enabled
                && here.irq_depth.load(Ordering::Relaxed) == 0
                && here.need_resched.load(Ordering::Relaxed)
            {
                run_resched_hook();
            }
        }
    }
    cpu::irq_restore(irq);
}

/// Keeps the current task on its CPU while it is alive.
pub struct PreemptGuard {
    armed: bool,
    _not_send: PhantomData<*mut ()>,
}

impl PreemptGuard {
    pub fn new() -> Self {
        Self { armed: disable(), _not_send: PhantomData }
    }
}

impl Default for PreemptGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PreemptGuard {
    fn drop(&mut self) {
        if self.armed {
            enable();
        }
    }
}
