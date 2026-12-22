//! Task scheduler.

mod percpu;
mod task;
mod wait;

pub use percpu::MAX_CPUS;
pub use task::{JoinHandle, SpawnError, Task, TaskId};
pub use wait::WaitQueue;

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;

use dx_arch::arch::percpu::PreemptGuard;
use dx_arch::arch::{self, cpu};
use crate::runtime::interrupts::CpuId;
use crate::runtime::ipi;
use crate::runtime::timer::{self, TimerError};
use percpu::{this_cpu, CPUS};
use task::state;

/// Time before a contended task is preempted.
pub const TIME_SLICE: Duration = Duration::from_millis(10);

/// Default stack size for [`spawn`].
pub const DEFAULT_STACK_SIZE: usize = 64 * 1024;

const IDLE_STACK_SIZE: usize = 32 * 1024;

/// Whether [`init`] has run.
static READY: AtomicBool = AtomicBool::new(false);
/// Whether [`start`] has enabled preemption.
static STARTED: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(2);
/// Existing non-idle tasks.
static LIVE_TASKS: AtomicUsize = AtomicUsize::new(0);
static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(0);

static SWITCHES: AtomicU64 = AtomicU64::new(0);
static WAKEUPS: AtomicU64 = AtomicU64::new(0);
static SLICE_TIMERS_ARMED: AtomicU64 = AtomicU64::new(0);
static SLICE_TIMERS_EXPIRED: AtomicU64 = AtomicU64::new(0);

/// Why [`start`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    /// [`init`] has not run.
    NotInitialized,
    /// The timer could not be scheduled.
    Timer(TimerError),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::NotInitialized => f.write_str("the scheduler is not initialized"),
            StartError::Timer(error) => write!(f, "no timer: {error}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedStats {
    /// Whether preemption is enabled.
    pub started: bool,
    /// Online CPUs.
    pub cpus: usize,
    /// Existing non-idle tasks.
    pub tasks: usize,
    /// Tasks waiting for a CPU.
    pub ready: usize,
    /// Context switches between tasks.
    pub context_switches: u64,
    /// Sleeping tasks woken.
    pub wakeups: u64,
    /// Time-slice timers armed.
    pub slice_timers_armed: u64,
    /// Expired time-slice timers.
    pub slice_timers_expired: u64,
}

pub fn stats() -> SchedStats {
    let cpus = ONLINE_CPUS.load(Ordering::Relaxed);
    SchedStats {
        started: STARTED.load(Ordering::Relaxed),
        cpus,
        tasks: LIVE_TASKS.load(Ordering::Relaxed),
        ready: CPUS[..cpus].iter().map(|pcpu| pcpu.nr_ready.load(Ordering::Relaxed) as usize).sum(),
        context_switches: SWITCHES.load(Ordering::Relaxed),
        wakeups: WAKEUPS.load(Ordering::Relaxed),
        slice_timers_armed: SLICE_TIMERS_ARMED.load(Ordering::Relaxed),
        slice_timers_expired: SLICE_TIMERS_EXPIRED.load(Ordering::Relaxed),
    }
}

fn alloc_id() -> TaskId {
    TaskId(NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

/// Initializes scheduling on the boot CPU.
pub fn init() -> Result<(), SpawnError> {
    if READY.load(Ordering::Acquire) {
        return Ok(());
    }

    let irq = cpu::irq_save();
    let result = init_boot_cpu();
    cpu::irq_restore(irq);
    result
}

fn init_boot_cpu() -> Result<(), SpawnError> {
    let boot = Task::adopt_running(TaskId::BOOT, "main");
    let idle = Task::new(alloc_id(), "idle/0", IDLE_STACK_SIZE, true, Box::new(idle_main))?;

    // SAFETY: once, on the boot CPU, before any other scheduler code runs.
    let here = unsafe { percpu::install(0) };
    arch::percpu::set_resched_hook(resched_hook);
    {
        let mut rq = here.rq.lock();
        rq.running = Some(Arc::clone(&boot));
        rq.idle = Some(idle);
        // The boot task is the only one that can be queued so far.
        rq.reserve_for(1);
    }
    here.current.store(Arc::as_ptr(&boot) as *mut Task, Ordering::Release);
    here.slice_start_ns.store(timer::now_ns(), Ordering::Relaxed);
    here.online.store(true, Ordering::Release);
    LIVE_TASKS.store(1, Ordering::Relaxed);
    ONLINE_CPUS.store(1, Ordering::Release);
    READY.store(true, Ordering::Release);
    Ok(())
}

/// Sets up scheduler state for the calling CPU, number `id`
pub fn attach_cpu(id: usize) {
    assert!(READY.load(Ordering::Acquire), "CPU attached before scheduler is online");
    assert!(id == ONLINE_CPUS.load(Ordering::Acquire) && id < MAX_CPUS, "CPU's must be attached in order");

    let idle = Task::adopt_idle(alloc_id(), &alloc::format!("idle/{id}"));

    // SAFETY: once, on this CPU, before any other scheduler code runs on it.
    let here = unsafe { percpu::install(id) };
    {
        let mut rq = here.rq.lock();
        rq.running = Some(Arc::clone(&idle));
        rq.idle = Some(Arc::clone(&idle));
    }
    here.current.store(Arc::as_ptr(&idle) as *mut Task, Ordering::Release);
    here.idle.store(true, Ordering::Relaxed);
    here.slice_start_ns.store(timer::now_ns(), Ordering::Relaxed);
}

/// Brings calling CPU into scheduling
pub fn run_cpu() -> ! {
    let here = this_cpu();
    // room for every existing task first, then become visible,
    // then top up for tasks that were spawned in between
    here.rq.lock().reserve_for(LIVE_TASKS.load(Ordering::Acquire));
    here.online.store(true, Ordering::Release);
    ONLINE_CPUS.fetch_add(1, Ordering::AcqRel);
    here.rq.lock().reserve_for(LIVE_TASKS.load(Ordering::Acquire));

    idle_main();
    unreachable!("idle loop returned");
}

/// Starts preemptive scheduling on the boot CPU.
pub fn start() -> Result<(), StartError> {
    if !READY.load(Ordering::Acquire) {
        return Err(StartError::NotInitialized);
    }
    if STARTED.load(Ordering::Acquire) {
        return Ok(());
    }
    if !timer::is_ready() {
        return Err(StartError::Timer(TimerError::NotReady))
    }

    this_cpu().slice_start_ns.store(timer::now_ns(), Ordering::Relaxed);
    STARTED.store(true, Ordering::Release);

    preempt_point();
    Ok(())
}

/// Whether preemption has started.
pub fn is_running() -> bool {
    STARTED.load(Ordering::Acquire)
}

/// Ends the running task's turn. Interrupts must be masked.
fn arm_slice_timer(here: &percpu::PerCpu) {
    if here.slice_armed.load(Ordering::Relaxed) {
        return;
    }
    // This callback captures nothing, so it does not allocate.
    match timer::after(TIME_SLICE, slice_expired) {
        Ok(handle) => {
            // SAFETY: interrupts are masked and only this CPU touches the cell.
            unsafe { *here.slice_timer.get() = Some(handle) };
            here.slice_armed.store(true, Ordering::Relaxed);
            SLICE_TIMERS_ARMED.fetch_add(1, Ordering::Relaxed);
        }
        // Reschedule at the next opportunity if no timer slot is available.
        Err(_) => here.hdr.need_resched.store(true, Ordering::Relaxed),
    }
}

/// Cancels the pending slice timer. Interrupts must be masked.
fn cancel_slice_timer(here: &percpu::PerCpu) {
    if !here.slice_armed.swap(false, Ordering::Relaxed) {
        return;
    }
    // SAFETY: interrupts are masked and only this CPU touches the cell.
    if let Some(handle) = unsafe { (*here.slice_timer.get()).take() } {
        timer::cancel(handle);
    }
}

fn slice_expired() {
    let here = this_cpu();
    here.slice_armed.store(false, Ordering::Relaxed);
    // SAFETY: interrupt handlers run with interrupts masked.
    unsafe { *here.slice_timer.get() = None };
    SLICE_TIMERS_EXPIRED.fetch_add(1, Ordering::Relaxed);
    if STARTED.load(Ordering::Relaxed) && here.nr_ready.load(Ordering::Relaxed) > 0 {
        here.hdr.need_resched.store(true, Ordering::Relaxed);
    }
}


/// Spawns a task on a [`DEFAULT_STACK_SIZE`] stack. It exits when `f` returns.
pub fn spawn<F>(name: &str, f: F) -> Result<JoinHandle, SpawnError>
where
    F: FnOnce() + Send + 'static,
{
    spawn_with_stack(name, DEFAULT_STACK_SIZE, f)
}

/// Like [`spawn`], with a page-rounded stack of at least `stack_size` bytes.
pub fn spawn_with_stack<F>(name: &str, stack_size: usize, f: F) -> Result<JoinHandle, SpawnError>
where
    F: FnOnce() + Send + 'static,
{
    if !READY.load(Ordering::Acquire) {
        return Err(SpawnError::NotInitialized);
    }

    let task = Task::new(alloc_id(), name, stack_size, false, Box::new(f))?;

    // Reserve room for every task in each run queue, so waking a task never
    // allocates (wake-ups can happen in interrupt handlers).
    let live = LIVE_TASKS.fetch_add(1, Ordering::AcqRel) + 1;
    for here in &CPUS[..ONLINE_CPUS.load(Ordering::Acquire)] {
        here.rq.lock().reserve_for(live);
    }

    make_ready(&task);
    preempt_point();
    Ok(JoinHandle { task })
}

/// Entry point for non-idle tasks.
extern "C" fn task_start() -> ! {
    // Context switches enter here with interrupts masked.
    finish_switch();
    cpu::irq_enable();

    // Release the task reference before `exit`.
    let entry = {
        let task = current();
        // SAFETY: this is the task itself, running for the first time.
        unsafe { task.take_entry() }
    };
    if let Some(entry) = entry {
        entry();
    }
    exit()
}

/// Ends the running task.
pub fn exit() -> ! {
    let task = current();
    LIVE_TASKS.fetch_sub(1, Ordering::AcqRel);

    // Do not preempt before switching away from this dead task. The next task
    // restores its own interrupt state.
    let _ = cpu::irq_save();
    task.state.store(state::DEAD, Ordering::SeqCst);
    task.exited.notify_all();
    // Drop this reference; `finish_switch` releases the last one after switching.
    drop(task);

    schedule_irqs_off();
    unreachable!("a dead task was scheduled again");
}

/// Runs as each CPU's idle task.
fn idle_main() {
    loop {
        cpu::irq_disable();
        let here = this_cpu();
        if here.hdr.need_resched.load(Ordering::Relaxed) || here.nr_ready.load(Ordering::Relaxed) > 0 {
            cpu::irq_enable();
        } else {
            // Unmask and sleep atomically to avoid missed wake-ups.
            cpu::irq_enable_and_wait();
        }
        schedule();
    }
}

/// Returns the task running on this CPU. Panics before [`init`].
fn current() -> Arc<Task> {
    let irq = cpu::irq_save();
    let ptr = this_cpu().current.load(Ordering::Acquire);
    assert!(!ptr.is_null(), "scheduler used before init");
    // SAFETY: `current` points to the task in `rq.running`, which keeps a
    // reference for as long as the task runs. The caller is that task.
    let task = unsafe {
        Arc::increment_strong_count(ptr);
        Arc::from_raw(ptr)
    };
    cpu::irq_restore(irq);
    task
}

/// Returns the running task's ID, or `None` before [`init`]. In an interrupt
/// handler, returns the interrupted task's ID.
pub fn current_id() -> Option<TaskId> {
    if !READY.load(Ordering::Acquire) {
        return None;
    }
    let irq = cpu::irq_save();
    let ptr = this_cpu().current.load(Ordering::Acquire);
    // SAFETY: as in `current`; this only reads the pointer, with interrupts masked.
    let id = (!ptr.is_null()).then(|| unsafe { (*ptr).id() });
    cpu::irq_restore(irq);
    id
}

/// Returns the CPU number, or 0 before [`init`]. May change between calls in a
/// preemptible task.
pub fn cpu_id() -> usize {
    if !READY.load(Ordering::Acquire) {
        return 0;
    }
    this_cpu().hdr.id()
}

/// Writes the running task's name and ID for fault reports, without a lock.
pub fn describe_current(out: &mut dyn fmt::Write) -> fmt::Result {
    if !READY.load(Ordering::Acquire) {
        return out.write_str("none (scheduler not initialized)");
    }
    let ptr = this_cpu().current.load(Ordering::Acquire);
    if ptr.is_null() {
        return out.write_str("none");
    }
    // SAFETY: the running task is alive; fault handlers already have interrupts masked.
    let task = unsafe { &*ptr };
    write!(out, "{} (task {})", task.name(), task.id())
}

/// Whether the caller can block.
pub fn can_block() -> bool {
    if !STARTED.load(Ordering::Relaxed) || !cpu::irqs_enabled() {
        return false;
    }
    let here = this_cpu();
    here.hdr.preempt_count.load(Ordering::Relaxed) == 0 && here.hdr.irq_depth.load(Ordering::Relaxed) == 0
}

/// Gives other tasks a turn if the caller [can block](can_block).
pub fn yield_now() {
    if can_block() {
        schedule();
    }
}

/// Sleeps for `duration`, returning `false` if the caller [cannot block](can_block).
pub fn sleep(duration: Duration) -> bool {
    if !can_block() {
        return false;
    }
    let deadline = timer::now_ns().saturating_add(wait::duration_ns(duration));
    wait::wait_core(None, Some(deadline), &mut || false);
    true
}

/// Makes a sleeping task runnable. Returns `false` if it was not asleep.
pub(crate) fn wake(task: &Arc<Task>) -> bool {
    // Prevent migration during the state change; dropping the guard may switch afterward.
    let _preempt = PreemptGuard::new();
    let woke = loop {
        match task.state.load(Ordering::Acquire) {
            state::BLOCKING => {
                if task
                    .state
                    .compare_exchange(state::BLOCKING, state::RUNNING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    break true;
                }
            }
            state::BLOCKED => {
                if task
                    .state
                    .compare_exchange(state::BLOCKED, state::READY, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    make_ready(task);
                    break true;
                }
            }
            _ => break false,
        }
    };
    if woke {
        WAKEUPS.fetch_add(1, Ordering::Relaxed);
    }
    woke
}

/// Selects a CPU for a newly runnable task
/// 
/// Prefers the least loaded one it may run
/// on, or its previous CPU (for cache locality) if that is no busier
fn select_cpu(task: &Task) -> usize {
    let online = ONLINE_CPUS.load(Ordering::Acquire).max(1);
    let allowed = task.affinity.load(Ordering::Relaxed);
    let last = task.last_cpu.load(Ordering::Relaxed) as usize;

    // Waiting tasks, plus the one running unless that is the idle task.
    let load = |id: usize| {
        let cpu = &CPUS[id];
        cpu.nr_ready.load(Ordering::Relaxed) as usize + usize::from(!cpu.idle.load(Ordering::Relaxed))
    };
    let Some(least_loaded) = (0..online).filter(|&id| allowed & (1u64 << id) != 0).min_by_key(|&id| load(id)) else {
        // The task may only run on CPUs that are not online.
        return 0;
    };
    if last < online && allowed & (1u64 << last) != 0 && load(last) <= load(least_loaded) {
        last
    } else {
        least_loaded
    }
}

/// The number of CPUs the scheduler runs on.
pub fn online_cpus() -> usize {
    ONLINE_CPUS.load(Ordering::Acquire)
}

/// Queues a ready task and requests a reschedule.
fn make_ready(task: &Arc<Task>) {
    // Stay on this CPU while comparing it to the target, so that a task that
    // migrates in between cannot skip the kick that the new CPU needs.
    let _preempt = PreemptGuard::new();
    let target = select_cpu(task);
    let here = &CPUS[target];
    {
        let mut rq = here.rq.lock();
        // `spawn` reserved capacity; this does not allocate.
        rq.ready.push_back(Arc::clone(task));
        here.nr_ready.fetch_add(1, Ordering::Relaxed);
    }
    here.hdr.need_resched.store(true, Ordering::Release);
    if target != cpu_id() {
        // Wake the CPU now, even if it is idle. If the IPI cannot be sent,
        // it still notices the flag at its next tick.
        let _ = ipi::reschedule(CpuId(target as u32));
    }
}


/// Called by `arch::percpu` with interrupts masked, when a CPU becomes
/// preemptible and a reschedule is wanted.
fn resched_hook() {
    if STARTED.load(Ordering::Relaxed) {
        schedule_irqs_off();
    }
}

/// Whether the CPU should reschedule now.
fn resched_wanted(here: &percpu::PerCpu) -> bool {
    STARTED.load(Ordering::Relaxed) && here.hdr.irq_depth.load(Ordering::Relaxed) == 0 && here.hdr.need_resched.load(Ordering::Relaxed)
}

/// Checks for pending preemption.
pub(crate) fn preempt_point() {
    // Raising and dropping the count runs the pending-reschedule check.
    drop(PreemptGuard::new());
}

/// Marks interrupt-handler entry.
pub(crate) fn irq_enter() -> bool {
    if !READY.load(Ordering::Relaxed) {
        return false;
    }
    this_cpu().hdr.irq_depth.fetch_add(1, Ordering::Relaxed);
    true
}

/// Marks interrupt-handler exit.
pub(crate) fn irq_exit(entered: bool) {
    if !entered {
        return;
    }
    let here = this_cpu();
    let depth = here.hdr.irq_depth.fetch_sub(1, Ordering::Relaxed) - 1;
    if depth == 0 && here.hdr.preempt_count.load(Ordering::Relaxed) == 0 && resched_wanted(here) {
        schedule_irqs_off();
    }
}


/// Runs another task if one is ready.
pub(crate) fn schedule() {
    debug_assert!(can_block() || !STARTED.load(Ordering::Relaxed), "schedule() where blocking is not allowed");
    let irq = cpu::irq_save();
    schedule_irqs_off();
    cpu::irq_restore(irq);
}

/// Picks and switches to the next task. Interrupts must be masked.
fn schedule_irqs_off() {
    let here = this_cpu();
    here.hdr.need_resched.store(false, Ordering::Relaxed);

    let mut rq = here.rq.lock();
    let prev = rq.running.take().expect("scheduler running without a task");

    if !prev.stack_intact() {
        panic!("kernel stack overflow in task {} ({})", prev.id(), prev.name());
    }

    let still_runnable = match prev.state.load(Ordering::Acquire) {
        // Remain runnable if a wake-up changed BLOCKING back to RUNNING.
        state::BLOCKING => prev
            .state
            .compare_exchange(state::BLOCKING, state::BLOCKED, Ordering::AcqRel, Ordering::Acquire)
            .is_err(),
        state::DEAD => false,
        _ => true,
    };
    if still_runnable && !prev.is_idle {
        prev.state.store(state::READY, Ordering::Release);
        rq.ready.push_back(Arc::clone(&prev));
        here.nr_ready.fetch_add(1, Ordering::Relaxed);
    }

    let next = match rq.ready.pop_front() {
        Some(task) => {
            here.nr_ready.fetch_sub(1, Ordering::Relaxed);
            task
        }
        None => Arc::clone(rq.idle.as_ref().expect("CPU has no idle task")),
    };

    let contended = !rq.ready.is_empty();
    let next_is_idle = next.is_idle;
    here.idle.store(next_is_idle, Ordering::Relaxed);

    if Arc::ptr_eq(&next, &prev) {
        // Nothing else to run.
        prev.state.store(state::RUNNING, Ordering::Release);
        rq.running = Some(prev);
        return;
    }

    // Wait for another CPU to finish switching away before using its stack.
    while next.on_cpu.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    next.on_cpu.store(true, Ordering::Relaxed);
    next.state.store(state::RUNNING, Ordering::Release);
    next.last_cpu.store(here.hdr.id() as u32, Ordering::Relaxed);

    let now = timer::now_ns();
    let started = here.slice_start_ns.swap(now, Ordering::Relaxed);
    prev.runtime_ns.fetch_add(now.wrapping_sub(started), Ordering::Relaxed);
    SWITCHES.fetch_add(1, Ordering::Relaxed);

    rq.running = Some(Arc::clone(&next));
    here.current.store(Arc::as_ptr(&next) as *mut Task, Ordering::Release);

    let prev_sp = prev.saved_sp.get();
    // SAFETY: `next` is off-CPU; its saved stack pointer is stable.
    let next_sp = unsafe { *next.saved_sp.get() };

    // `finish_switch` releases `prev` after the next task starts.
    // SAFETY: interrupts are masked, and only this CPU accesses the cell.
    unsafe { *here.switched_from.get() = Some(prev) };

    // Avoid holding the lock across a switch that may not return.
    drop(next);
    drop(rq);

    // Arm a slice timer only when other tasks are waiting.
    if next_is_idle {
        cancel_slice_timer(here);
    } else if contended {
        arm_slice_timer(here);
    }

    // SAFETY: `next_sp` is off-CPU, `prev_sp` remains valid, and interrupts are masked.
    unsafe { arch::context::switch(prev_sp, next_sp) };

    finish_switch();
}

fn finish_switch() {
    let here = this_cpu();
    // SAFETY: interrupts are masked, and only this CPU accesses the cell.
    let prev = unsafe { (*here.switched_from.get()).take() };
    if let Some(prev) = prev {
        // Its context is saved, so another CPU may run it.
        prev.on_cpu.store(false, Ordering::Release);
        // If dead, this last reference frees the switched-out stack.
        drop(prev);
    }
}
