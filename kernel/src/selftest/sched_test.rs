use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use core::time::Duration;

use dx_kcore::runtime::sched::{self, Mutex, WaitQueue};
use dx_kcore::runtime::{timer, work};

const PATIENCE: Duration = Duration::from_millis(1500);

/// spins until `done` or the time is up; preemptible
fn spin_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = timer::now_ns() + PATIENCE.as_nanos() as u64;
    while !done() {
        if timer::now_ns() >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// like `spin_until`, but doesn't compete with its task
fn poll_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = timer::now_ns() + PATIENCE.as_nanos() as u64;
    while !done() {
        if timer::now_ns() >= deadline {
            return false;
        }
        sched::sleep(Duration::from_millis(1));
    }
    true
}

static SPAWNED_RAN: AtomicBool = AtomicBool::new(false);

fn spawn_and_join() -> Result<(), &'static str> {
    let task = sched::spawn("test/join", || SPAWNED_RAN.store(true, Ordering::Release)).map_err(|_| "spawn failed")?;
    let id = task.id();
    if Some(id) == sched::current_id() {
        return Err("a new task has the creator's id");
    }
    task.join();
    if !SPAWNED_RAN.load(Ordering::Acquire) {
        return Err("join returned before the task ran");
    }
    Ok(())
}

static YIELD_COUNT: AtomicU32 = AtomicU32::new(0);

fn yielding_tasks() -> Result<(), &'static str> {
    const TASKS: u32 = 6;
    const ROUNDS: u32 = 50;
    let mut handles = alloc::vec::Vec::new();
    for _ in 0..TASKS {
        let handle = sched::spawn("test/yield", || {
            for _ in 0..ROUNDS {
                YIELD_COUNT.fetch_add(1, Ordering::Relaxed);
                sched::yield_now();
            }
        })
            .map_err(|_| "spawn failed")?;
        handles.push(handle);
    }
    for handle in handles {
        handle.join();
    }
    if YIELD_COUNT.load(Ordering::Relaxed) != TASKS * ROUNDS {
        return Err("yielding tasks did not all finish their rounds");
    }
    Ok(())
}

static STOP_SPINNER: AtomicBool = AtomicBool::new(false);
static LATE_RAN: AtomicBool = AtomicBool::new(false);

fn preemption() -> Result<(), &'static str> {
    let spinner = sched::spawn("test/spinner", || {
        while !STOP_SPINNER.load(Ordering::Relaxed) {
            core::hint::spin_loop();
        }
    })
        .map_err(|_| "spawn failed")?;
    let late = sched::spawn("test/late", || LATE_RAN.store(true, Ordering::Release)).map_err(|_| "spawn failed")?;

    let ran = spin_until(|| LATE_RAN.load(Ordering::Acquire));
    STOP_SPINNER.store(true, Ordering::Relaxed);
    spinner.join();
    late.join();
    if !ran {
        return Err("a task never ran while two others were spinning (no preemption)");
    }
    Ok(())
}

fn sleeping() -> Result<(), &'static str> {
    let start = timer::now_ns();
    if !sched::sleep(Duration::from_millis(20)) {
        return Err("sleep refused where blocking is allowed");
    }
    let elapsed = timer::now_ns() - start;
    if elapsed < 20_000_000 {
        return Err("slept for less than asked");
    }
    if elapsed > PATIENCE.as_nanos() as u64 {
        return Err("slept far longer than asked");
    }
    Ok(())
}

static WAKE_ORDER: AtomicU64 = AtomicU64::new(0);

fn sleepers_wake_in_order() -> Result<(), &'static str> {
    let mut handles = alloc::vec::Vec::new();
    for id in 1..=4u64 {
        let delay = Duration::from_millis(15 * (5 - id));
        let handle = sched::spawn("test/sleeper", move || {
            sched::sleep(delay);
            WAKE_ORDER.store(WAKE_ORDER.load(Ordering::Relaxed) * 10 + id, Ordering::Relaxed);
        })
            .map_err(|_| "spawn failed")?;
        handles.push(handle);
    }
    for handle in handles {
        handle.join();
    }
    if WAKE_ORDER.load(Ordering::Relaxed) != 4321 {
        return Err("sleepers did not wake in deadline order");
    }
    Ok(())
}

static QUEUE: WaitQueue = WaitQueue::new();
static READY: AtomicBool = AtomicBool::new(false);
static WOKEN: AtomicBool = AtomicBool::new(false);

fn wait_queue_notify() -> Result<(), &'static str> {
    let waiter = sched::spawn("test/waiter", || {
        QUEUE.wait_until(|| READY.load(Ordering::Acquire));
        WOKEN.store(true, Ordering::Release);
    })
        .map_err(|_| "spawn failed")?;

    // Let it get to sleep first, then signal.
    sched::sleep(Duration::from_millis(20));
    if WOKEN.load(Ordering::Acquire) {
        return Err("waiter returned before the condition was true");
    }
    READY.store(true, Ordering::Release);
    QUEUE.notify_one();
    waiter.join();
    if !WOKEN.load(Ordering::Acquire) {
        return Err("waiter was not woken");
    }
    Ok(())
}

fn wait_timeout() -> Result<(), &'static str> {
    let queue = WaitQueue::new();
    let start = timer::now_ns();
    if queue.wait_until_timeout(Some(Duration::from_millis(30)), || false) {
        return Err("a wait for a condition that never holds said it was met");
    }
    if timer::now_ns() - start < 30_000_000 {
        return Err("wait timed out early");
    }
    // A condition that is already true must not wait at all.
    let start = timer::now_ns();
    if !queue.wait_until_timeout(Some(Duration::from_millis(500)), || true) || timer::now_ns() - start > 100_000_000 {
        return Err("a true condition waited");
    }
    Ok(())
}

static IRQ_QUEUE: WaitQueue = WaitQueue::new();
static IRQ_FLAG: AtomicBool = AtomicBool::new(false);
static IRQ_WOKEN: AtomicBool = AtomicBool::new(false);

fn wake_from_interrupt() -> Result<(), &'static str> {
    let waiter = sched::spawn("test/irq-waiter", || {
        IRQ_QUEUE.wait_until(|| IRQ_FLAG.load(Ordering::Acquire));
        IRQ_WOKEN.store(true, Ordering::Release);
    })
        .map_err(|_| "spawn failed")?;
    timer::after(Duration::from_millis(15), || {
        IRQ_FLAG.store(true, Ordering::Release);
        IRQ_QUEUE.notify_all();
    })
        .map_err(|_| "timer refused")?;
    waiter.join();
    if !IRQ_WOKEN.load(Ordering::Acquire) {
        return Err("waiter was not woken from interrupt context");
    }
    Ok(())
}

static PING: WaitQueue = WaitQueue::new();
static TURN: AtomicU32 = AtomicU32::new(0);

fn ping_pong() -> Result<(), &'static str> {
    const ROUNDS: u32 = 400;
    let mut handles = alloc::vec::Vec::new();
    for parity in 0..2u32 {
        let handle = sched::spawn("test/pingpong", move || {
            for _ in 0..ROUNDS {
                PING.wait_until(|| TURN.load(Ordering::Acquire) % 2 == parity);
                TURN.fetch_add(1, Ordering::AcqRel);
                PING.notify_all();
            }
        })
            .map_err(|_| "spawn failed")?;
        handles.push(handle);
    }
    if !poll_until(|| handles.iter().all(|handle| handle.is_finished())) {
        return Err("ping-pong stalled (a wake-up was lost)");
    }
    for handle in handles {
        handle.join();
    }
    if TURN.load(Ordering::Acquire) != 2 * ROUNDS {
        return Err("ping-pong lost or repeated a turn");
    }
    Ok(())
}

static STRESS_QUEUE: WaitQueue = WaitQueue::new();
static STRESS_TICKETS: AtomicU32 = AtomicU32::new(0);
static STRESS_WORK: AtomicU32 = AtomicU32::new(0);

/// random mix of everything
fn stress() -> Result<(), &'static str> {
    const TASKS: u32 = 8;
    const STEPS: u32 = 150;
    let mut handles = alloc::vec::Vec::new();
    for id in 0..TASKS {
        let handle = sched::spawn("test/stress", move || {
            // xorshift
            let mut x: u32 = 0x9E37_79B9 ^ (id + 1).wrapping_mul(0x85EB_CA6B);
            for _ in 0..STEPS {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                match x % 6 {
                    0 => {
                        // burn some time preemptibly.
                        let until = timer::now_ns() + 50_000;
                        while timer::now_ns() < until {
                            core::hint::spin_loop();
                        }
                    }
                    1 => sched::yield_now(),
                    2 => {
                        sched::sleep(Duration::from_micros(500 + u64::from(x % 1500)));
                    }
                    3 => {
                        STRESS_QUEUE.wait_until_timeout(Some(Duration::from_millis(2)), || {
                            let tickets = STRESS_TICKETS.load(Ordering::Acquire);
                            tickets > 0
                                && STRESS_TICKETS
                                .compare_exchange(tickets, tickets - 1, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                        });
                    }
                    4 => {
                        STRESS_TICKETS.fetch_add(1, Ordering::AcqRel);
                        STRESS_QUEUE.notify_one();
                    }
                    _ => {
                        // May be refused if the queue is full; that is fine here.
                        let _ = work::submit(|| {
                            STRESS_WORK.fetch_add(1, Ordering::Relaxed);
                        });
                    }
                }
            }
        })
            .map_err(|_| "spawn failed")?;
        handles.push(handle);
    }
    if !poll_until(|| handles.iter().all(|handle| handle.is_finished())) {
        return Err("stress tasks did not finish (stuck sleeper or lost wake-up)");
    }
    for handle in handles {
        handle.join();
    }
    work::wait_idle();
    Ok(())
}

fn tickless() -> Result<(), &'static str> {
    // let previous tests left behind finish.
    sched::sleep(Duration::from_millis(20));
    
    let fired = timer::stats().fired;
    sched::sleep(Duration::from_millis(100));
    if timer::stats().fired - fired > 3 {
        return Err("timer callbacks kept firing while the CPU was idle");
    }
    
    let armed = sched::stats().slice_timers_armed;
    let until = timer::now_ns() + 50_000_000;
    while timer::now_ns() < until {
        core::hint::spin_loop();
    }
    if sched::stats().slice_timers_armed != armed {
        return Err("a task alone on the CPU got a time-slice timer");
    }
    
    let armed = sched::stats().slice_timers_armed;
    preemption()?;
    if sched::stats().slice_timers_armed == armed {
        return Err("competing tasks did not arm a time-slice timer");
    }
    Ok(())
}

static WORK_TASK: AtomicU64 = AtomicU64::new(0);
static WORK_DONE: AtomicU32 = AtomicU32::new(0);

fn worker_runs_work() -> Result<(), &'static str> {
    let me = sched::current_id().map_or(0, |id| id.as_u64());

    work::submit(|| {
        WORK_TASK.store(sched::current_id().map_or(0, |id| id.as_u64()), Ordering::Relaxed);
        sched::sleep(Duration::from_millis(5));
        WORK_DONE.fetch_add(1, Ordering::Release);
    })
        .map_err(|_| "submit failed")?;
    work::wait_idle();
    if WORK_DONE.load(Ordering::Acquire) != 1 {
        return Err("wait_idle returned before the item finished");
    }
    let worker = WORK_TASK.load(Ordering::Relaxed);
    if worker == 0 || worker == me {
        return Err("the item did not run on the worker task");
    }

    // from interrupt context
    timer::after(Duration::from_millis(10), || {
        let _ = work::submit(|| {
            WORK_DONE.fetch_add(1, Ordering::Release);
        });
    })
        .map_err(|_| "timer refused")?;
    if !poll_until(|| WORK_DONE.load(Ordering::Acquire) == 2) {
        return Err("work submitted from an interrupt handler never ran");
    }
    work::wait_idle();
    Ok(())
}

static COUNTER: Mutex<u32> = Mutex::new(0);

/// Tasks sleep while holding the lock, so the others have to queue for it.
fn mutex_excludes() -> Result<(), &'static str> {
    const TASKS: u32 = 4;
    const ROUNDS: u32 = 10;
    *COUNTER.lock() = 0;

    let held = COUNTER.lock();
    if COUNTER.try_lock().is_some() {
        return Err("a held mutex was taken again");
    }
    drop(held);

    let mut handles = alloc::vec::Vec::new();
    for _ in 0..TASKS {
        let handle = sched::spawn("test/mutex", || {
            for _ in 0..ROUNDS {
                let mut count = COUNTER.lock();
                let before = *count;
                sched::sleep(Duration::from_millis(1));
                *count = before + 1;
            }
        })
            .map_err(|_| "spawn failed")?;
        handles.push(handle);
    }
    for handle in handles {
        handle.join();
    }
    if *COUNTER.lock() != TASKS * ROUNDS {
        return Err("two tasks held a mutex at once");
    }
    Ok(())
}

pub fn run() -> Result<(), &'static str> {
    SPAWNED_RAN.store(false, Ordering::Relaxed);
    YIELD_COUNT.store(0, Ordering::Relaxed);
    STOP_SPINNER.store(false, Ordering::Relaxed);
    LATE_RAN.store(false, Ordering::Relaxed);
    WAKE_ORDER.store(0, Ordering::Relaxed);
    READY.store(false, Ordering::Relaxed);
    WOKEN.store(false, Ordering::Relaxed);
    IRQ_FLAG.store(false, Ordering::Relaxed);
    IRQ_WOKEN.store(false, Ordering::Relaxed);
    TURN.store(0, Ordering::Relaxed);
    STRESS_TICKETS.store(0, Ordering::Relaxed);
    STRESS_WORK.store(0, Ordering::Relaxed);
    WORK_TASK.store(0, Ordering::Relaxed);
    WORK_DONE.store(0, Ordering::Relaxed);

    let before = sched::stats();
    if !before.started {
        return Err("the scheduler is not running");
    }
    if !sched::can_block() {
        return Err("the main thread cannot block");
    }

    spawn_and_join()?;
    yielding_tasks()?;
    preemption()?;
    sleeping()?;
    sleepers_wake_in_order()?;
    wait_queue_notify()?;
    mutex_excludes()?;
    wait_timeout()?;
    wake_from_interrupt()?;
    worker_runs_work()?;
    ping_pong()?;
    tickless()?;
    stress()?;


    let after = sched::stats();
    if after.context_switches <= before.context_switches {
        return Err("no context switch was counted");
    }
    if after.tasks != before.tasks {
        return Err("tasks leaked: finished tasks are still counted");
    }
    Ok(())
}
