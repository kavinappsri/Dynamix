//! The scheduler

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

use crate::arch::{self, cpu};
use crate::runtime::timer::{self, TimerError};
use percpu::{this_cpu, CPUS};
use task::state;

/// How long a task can keep the CPU while another one is waiting for it
pub const TIME_SLICE: Duration = Duration::from_millis(10);

/// The stack size [`spawn`] gives a task
pub const DEFAULT_STACK_SIZE: usize = 64 * 1024;

const IDLE_STACK_SIZE: usize = 32 * 1024;

/// [`init`] has run: the boot context is a task and the per-CPU state exists.
static READY: AtomicBool = AtomicBool::new(false);
/// [`start`] has run, tasks are preempted and blocking calls block.
static STARTED: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(2);
/// Tasks that exist and can be queued: everything but idle tasks and the dead.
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

/// Counters for diagnostics; see [`stats`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedStats {
    /// Whether tasks are being preempted ([`start`] has run).
    pub started: bool,
    /// CPUs running tasks.
    pub cpus: usize,
    /// Tasks that exist (not counting the idle tasks).
    pub tasks: usize,
    /// Tasks waiting for a CPU right now.
    pub ready: usize,
    /// Switches from one task to another.
    pub context_switches: u64,
    /// Sleeping tasks that were woken.
    pub wakeups: u64,
    /// Time-slice timers arme
    pub slice_timers_armed: u64,
    /// Time-slice timers that expired (the rest were canceled).
    pub slice_timers_expired: u64,
}

/// A snapshot of the scheduler's counters.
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

/// Sets the scheduler up on the boot CPU: the code that is running becomes
/// the first task (id [`TaskId::BOOT`], named `main`, keeping the stack it
/// booted with), and the CPU gets an idle task.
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

/// Starts preemptive scheduling on the boot CPU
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

/// Whether [`start`] has run, i.e. whether tasks are preempted and blocking
/// calls block.
pub fn is_running() -> bool {
    STARTED.load(Ordering::Acquire)
}

/// Makes sure the running task's turn will end. Interrupts must be masked.
fn arm_slice_timer(here: &percpu::PerCpu) {
    if here.slice_armed.load(Ordering::Relaxed) {
        return;
    }
    // The callback captures nothing, so this does not allocate.
    match timer::after(TIME_SLICE, slice_expired) {
        Ok(handle) => {
            // SAFETY: interrupts are masked and only this CPU touches the cell.
            unsafe { *here.slice_timer.get() = Some(handle) };
            here.slice_armed.store(true, Ordering::Relaxed);
            SLICE_TIMERS_ARMED.fetch_add(1, Ordering::Relaxed);
        }
        // The timer table is full. Ask for a reschedule at the next chance
        // instead: the task loses the rest of its turn, but is not stuck with
        // a CPU hog.
        Err(_) => here.need_resched.store(true, Ordering::Relaxed),
    }
}

/// Drops the pending slice timer, if there is one, so that a CPU that is
/// about to idle is not woken for nothing. Interrupts must be masked.
fn cancel_slice_timer(here: &percpu::PerCpu) {
    if !here.slice_armed.swap(false, Ordering::Relaxed) {
        return;
    }
    // SAFETY: interrupts are masked and only this CPU touches the cell.
    if let Some(handle) = unsafe { (*here.slice_timer.get()).take() } {
        timer::cancel(handle);
    }
}

/// The slice timer expired, in interrupt context: the running task has had its
/// turn, if anything else wants one.
fn slice_expired() {
    let here = this_cpu();
    here.slice_armed.store(false, Ordering::Relaxed);
    // SAFETY: interrupt handlers run with interrupts masked.
    unsafe { *here.slice_timer.get() = None };
    SLICE_TIMERS_EXPIRED.fetch_add(1, Ordering::Relaxed);
    if STARTED.load(Ordering::Relaxed) && here.nr_ready.load(Ordering::Relaxed) > 0 {
        here.need_resched.store(true, Ordering::Relaxed);
    }
}


/// Creates a task running `f`, with a [`DEFAULT_STACK_SIZE`] stack, and makes
/// it runnable. The task ends when `f` returns.
pub fn spawn<F>(name: &str, f: F) -> Result<JoinHandle, SpawnError>
where
    F: FnOnce() + Send + 'static,
{
    spawn_with_stack(name, DEFAULT_STACK_SIZE, f)
}

/// Like [`spawn`], with a stack of at least `stack_size` bytes (rounded up to
/// whole pages). Remember an interrupt handler runs on top of it.
pub fn spawn_with_stack<F>(name: &str, stack_size: usize, f: F) -> Result<JoinHandle, SpawnError>
where
    F: FnOnce() + Send + 'static,
{
    if !READY.load(Ordering::Acquire) {
        return Err(SpawnError::NotInitialized);
    }

    let task = Task::new(alloc_id(), name, stack_size, false, Box::new(f))?;

    // Every run queue must be able to hold every task, so that waking one
    // never allocates (it can happen in an interrupt handler).
    let live = LIVE_TASKS.fetch_add(1, Ordering::AcqRel) + 1;
    for here in &CPUS[..ONLINE_CPUS.load(Ordering::Acquire)] {
        here.rq.lock().reserve_for(live);
    }

    make_ready(&task);
    preempt_point();
    Ok(JoinHandle { task })
}

/// Where every task but the idle ones begins. `Task::new` points the fresh
/// stack's return address at this.
extern "C" fn task_start() -> ! {
    // We got here by being switched to, with interrupts masked.
    finish_switch();
    cpu::irq_enable();

    // The task reference must be gone before `exit`, which never returns.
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

/// Ends the running task. A task that returns from its closure ends the same way.
pub fn exit() -> ! {
    let task = current();
    LIVE_TASKS.fetch_sub(1, Ordering::AcqRel);

    // Once the task is dead the next switch away from it is for good, so
    // nothing may preempt it between here and that switch. The interrupt
    // state is deliberately not restored: whatever runs next restores its own.
    let _ = cpu::irq_save();
    task.state.store(state::DEAD, Ordering::SeqCst);
    task.exited.notify_all();
    // The CPU holds the last reference it needs (see `finish_switch`); ours
    // must not be left behind on a stack that is about to be freed.
    drop(task);

    schedule_irqs_off();
    unreachable!("a dead task was scheduled again");
}

/// The body of every CPU's idle task.
fn idle_main() {
    loop {
        cpu::irq_disable();
        let here = this_cpu();
        if here.need_resched.load(Ordering::Relaxed) || here.nr_ready.load(Ordering::Relaxed) > 0 {
            cpu::irq_enable();
        } else {
            // Unmasks and sleeps in one step, so a wake-up cannot slip in between.
            cpu::irq_enable_and_wait();
        }
        // Runs whatever became ready; returns at once if nothing did.
        schedule();
    }
}

/// The task running on this CPU.
///
/// # Panics
/// If called before [`init`].
fn current() -> Arc<Task> {
    let irq = cpu::irq_save();
    let ptr = this_cpu().current.load(Ordering::Acquire);
    assert!(!ptr.is_null(), "scheduler used before init");
    // SAFETY: `current` points at the task in `rq.running`, which holds a
    // reference for as long as it is running, and the caller is that task.
    let task = unsafe {
        Arc::increment_strong_count(ptr);
        Arc::from_raw(ptr)
    };
    cpu::irq_restore(irq);
    task
}

/// The id of the running task, or `None` before [`init`]. In an interrupt
/// handler this is the task that was interrupted.
pub fn current_id() -> Option<TaskId> {
    if !READY.load(Ordering::Acquire) {
        return None;
    }
    let irq = cpu::irq_save();
    let ptr = this_cpu().current.load(Ordering::Acquire);
    // SAFETY: as in `current`; only read, and interrupts are masked.
    let id = (!ptr.is_null()).then(|| unsafe { (*ptr).id() });
    cpu::irq_restore(irq);
    id
}

/// The number of the CPU this runs on (0 before [`init`]). In a task that can
/// be preempted the answer may be stale by the time it is used: a task can be
/// moved to another CPU at any point where it is not holding a lock or
/// masking interrupts.
pub fn cpu_id() -> usize {
    if !READY.load(Ordering::Acquire) {
        return 0;
    }
    this_cpu().id.load(Ordering::Relaxed) as usize
}

/// Writes the running task's name and id, for fault reports. Takes no lock, so it is safe in a fault handler.
pub fn describe_current(out: &mut dyn fmt::Write) -> fmt::Result {
    if !READY.load(Ordering::Acquire) {
        return out.write_str("none (scheduler not initialized)");
    }
    let ptr = this_cpu().current.load(Ordering::Acquire);
    if ptr.is_null() {
        return out.write_str("none");
    }
    // SAFETY: the running task is alive. A fault handler is the one caller
    // that can't mask interrupts first, but it runs with them masked already.
    let task = unsafe { &*ptr };
    write!(out, "{} (task {})", task.name(), task.id())
}

/// Whether the caller may block right now: the scheduler is started, and the
/// caller is a task (not an interrupt handler) with interrupts unmasked and
/// preemption enabled.
pub fn can_block() -> bool {
    if !STARTED.load(Ordering::Relaxed) || !cpu::irqs_enabled() {
        return false;
    }
    let here = this_cpu();
    here.preempt_count.load(Ordering::Relaxed) == 0 && here.irq_depth.load(Ordering::Relaxed) == 0
}

/// Gives other tasks a turn. Returns immediately if none is waiting, or if
/// the caller [cannot block](can_block).
pub fn yield_now() {
    if can_block() {
        schedule();
    }
}

/// Puts the running task to sleep for at least `duration`. Returns `false`,
/// without sleeping, where the caller [cannot block](can_block); the caller
/// then decides what to do instead (busy-wait, usually).
pub fn sleep(duration: Duration) -> bool {
    if !can_block() {
        return false;
    }
    let deadline = timer::now_ns().saturating_add(wait::duration_ns(duration));
    wait::wait_core(None, Some(deadline), &mut || false);
    true
}

/// Makes a sleeping task runnable. Returns whether it was woken: `false` if it
/// was not asleep (already running or queued, or dead).
pub(crate) fn wake(task: &Arc<Task>) -> bool {
    // Keeps this from being moved to another CPU or switched away from in the
    // middle (and gives `preempt_enable` a chance to switch to the woken task).
    preempt_disable();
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
    preempt_enable();
    woke
}

/// Picks the CPU for a task that just became runnable.
fn select_cpu(task: &Task) -> usize {
    let online = ONLINE_CPUS.load(Ordering::Acquire).max(1);
    let allowed = task.affinity.load(Ordering::Relaxed);
    let last = task.last_cpu.load(Ordering::Relaxed) as usize;
    // Where it ran last, while its cache is still warm; else the first CPU
    // that is allowed. (Spreading load is for the load balancer.)
    if last < online && allowed & (1u64 << last) != 0 {
        return last;
    }
    (0..online).find(|&id| allowed & (1u64 << id) != 0).unwrap_or(0)
}

/// Puts a task whose state is already `READY` on a run queue and asks that
/// CPU to look at it.
fn make_ready(task: &Arc<Task>) {
    let target = select_cpu(task);
    let here = &CPUS[target];
    {
        let mut rq = here.rq.lock();
        // Capacity was reserved by `spawn`, so this does not allocate.
        rq.ready.push_back(Arc::clone(task));
        here.nr_ready.fetch_add(1, Ordering::Relaxed);
    }
    // A task that slept has used less than its share, so it runs at the
    // CPU's next chance instead of waiting for the end of the current turn.
    // That keeps wake-ups (an interrupt's deferred work, a keypress) snappy.
    //
    // SMP: when `target` is not this CPU this only sets a flag that CPU
    // looks at on its own next interrupt or tick. A reschedule IPI belongs here.
    here.need_resched.store(true, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Preemption control
// ---------------------------------------------------------------------------

/// Whether the CPU should reschedule if it is allowed to right now.
fn resched_wanted(here: &percpu::PerCpu) -> bool {
    STARTED.load(Ordering::Relaxed) && here.irq_depth.load(Ordering::Relaxed) == 0 && here.need_resched.load(Ordering::Relaxed)
}

/// Stops the scheduler from switching away from the running task until the
/// matching [`preempt_enable`]. Nests. Does nothing before [`init`].
pub fn preempt_disable() {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    // Masked so the task cannot move to another CPU between finding the
    // CPU's block and bumping its counter.
    let irq = cpu::irq_save();
    this_cpu().preempt_count.fetch_add(1, Ordering::Relaxed);
    cpu::irq_restore(irq);
}

/// Undoes one [`preempt_disable`]. If that makes preemption possible again and
/// a switch was asked for in the meantime, switches now.
pub fn preempt_enable() {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    let was_enabled = cpu::irqs_enabled();
    let irq = cpu::irq_save();
    let here = this_cpu();
    let count = here.preempt_count.load(Ordering::Relaxed);
    // 0: unmatched. The scheduler came up while a lock was held, say.
    if count != 0 {
        here.preempt_count.store(count - 1, Ordering::Relaxed);
        // Only where the caller could have been preempted anyway: with
        // interrupts masked the caller expects not to be switched away from.
        if count == 1 && was_enabled && resched_wanted(here) {
            schedule_irqs_off();
        }
    }
    cpu::irq_restore(irq);
}

/// A place where the running task can be switched away from if something more
/// urgent became ready, and nothing prevents it.
pub(crate) fn preempt_point() {
    preempt_disable();
    preempt_enable();
}

/// The start of every interrupt handler
pub(crate) fn irq_enter() -> bool {
    if !READY.load(Ordering::Relaxed) {
        return false;
    }
    this_cpu().irq_depth.fetch_add(1, Ordering::Relaxed);
    true
}

/// The end of every interrupt handler
pub(crate) fn irq_exit(entered: bool) {
    if !entered {
        return;
    }
    let here = this_cpu();
    let depth = here.irq_depth.fetch_sub(1, Ordering::Relaxed) - 1;
    if depth == 0 && here.preempt_count.load(Ordering::Relaxed) == 0 && resched_wanted(here) {
        // Interrupt handlers run with interrupts masked.
        schedule_irqs_off();
    }
}

// ---------------------------------------------------------------------------
// The switch
// ---------------------------------------------------------------------------

/// Lets another task run if there is one
pub(crate) fn schedule() {
    debug_assert!(can_block() || !STARTED.load(Ordering::Relaxed), "schedule() where blocking is not allowed");
    let irq = cpu::irq_save();
    schedule_irqs_off();
    cpu::irq_restore(irq);
}

/// Picks the next task and switches to it. Interrupts must be masked
fn schedule_irqs_off() {
    let here = this_cpu();
    here.need_resched.store(false, Ordering::Relaxed);

    let mut rq = here.rq.lock();
    let prev = rq.running.take().expect("scheduler running without a task");

    if !prev.stack_intact() {
        panic!("kernel stack overflow in task {} ({})", prev.id(), prev.name());
    }

    // What happens to the task that was running?
    let still_runnable = match prev.state.load(Ordering::Acquire) {
        // It said it would sleep. That holds unless someone woke it since,
        // which turned the state back to RUNNING.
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

    if Arc::ptr_eq(&next, &prev) {
        // Nothing else to run (or the only other candidate was itself).
        prev.state.store(state::RUNNING, Ordering::Release);
        rq.running = Some(prev);
        return;
    }

    // `next` may have been queued by a wake-up on another CPU a moment before
    // that CPU finished switching away from it. Its stack is not ours until it has.
    while next.on_cpu.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    next.on_cpu.store(true, Ordering::Relaxed);
    next.state.store(state::RUNNING, Ordering::Release);
    next.last_cpu.store(here.id.load(Ordering::Relaxed), Ordering::Relaxed);

    let now = timer::now_ns();
    let started = here.slice_start_ns.swap(now, Ordering::Relaxed);
    prev.runtime_ns.fetch_add(now.wrapping_sub(started), Ordering::Relaxed);
    SWITCHES.fetch_add(1, Ordering::Relaxed);

    rq.running = Some(Arc::clone(&next));
    here.current.store(Arc::as_ptr(&next) as *mut Task, Ordering::Release);

    let prev_sp = prev.saved_sp.get();
    // SAFETY: `next` is off every CPU (checked above), so its saved stack
    // pointer is stable and was written before `on_cpu` was cleared.
    let next_sp = unsafe { *next.saved_sp.get() };

    // `prev` stays alive, and with it the `saved_sp` the switch writes to,
    // until the task that starts running releases it in `finish_switch`.
    // SAFETY: interrupts are masked and only this CPU touches the cell.
    unsafe { *here.switched_from.get() = Some(prev) };

    // The lock and the extra reference must not be held across the switch: a
    // task that never returns here (a dead one) would never release them.
    drop(next);
    drop(rq);

    // Time slices (see above): the CPU is about to idle, so nothing should
    // wake it; or it is about to run a task that others are waiting behind.
    if next_is_idle {
        cancel_slice_timer(here);
    } else if contended {
        arm_slice_timer(here);
    }

    // SAFETY: `next_sp` is a context that is not running, `prev_sp` stays
    // valid (see above), and interrupts are masked.
    unsafe { arch::context::switch(prev_sp, next_sp) };

    // Running again, as the task that was switched away from above.
    finish_switch();
}

fn finish_switch() {
    let here = this_cpu();
    // SAFETY: interrupts are masked, and only this CPU touches the cell.
    let prev = unsafe { (*here.switched_from.get()).take() };
    if let Some(prev) = prev {
        // Its context is saved completely now, so another CPU may take it.
        prev.on_cpu.store(false, Ordering::Release);
        // If it was dead this is the last reference, and frees the stack we
        // are no longer on.
        drop(prev);
    }
}
