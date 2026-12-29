//! Clock, delays, and interrupt-driven timers.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use dx_base::util::error::impl_error;

use dx_arch::arch::percpu::{self, PreemptGuard};
use dx_arch::arch::{self, cpu};
use crate::runtime::interrupts::{self, Irq, IrqError, IrqStatus};
use dx_arch::sync::{IrqSpinLock, StaticCell};
use dx_base::util::irq::MAX_CPUS;

/// One-shot timer for a free-running clock.
pub trait EventTimer: Sync {
    /// Initializes disarmed and returns its interrupt, or `None` if unavailable.
    /// Called by [`crate::runtime::timer::init`] after interrupts are ready.
    fn init(&self) -> Option<Irq>;

    /// Prepares the calling CPU's own copy of the timer,
    fn init_this_cpu(&self) {}

    /// Replaces the calling CPU's deadline; a past deadline fires immediately.
    fn arm(&self, deadline_ns: u64);

    /// Stops the calling CPU's timer and clears its interrupt.
    fn disarm(&self);
}

/// The timer offered by a driver; see [`offer_event_source`].
static EVENT_SOURCE: StaticCell<&'static dyn EventTimer> = StaticCell::uninit();

/// Offers `source` as the event timer. The first offer is kept; later ones are ignored.
/// Called as drivers bind, before [`init`].
pub fn offer_event_source(source: &'static dyn EventTimer) {
    EVENT_SOURCE.get_or_init(|| source);
}

fn event_source() -> Option<&'static dyn EventTimer> {
    EVENT_SOURCE.get().copied()
}

/// Maximum number of timers that can be pending at once on each CPU.
pub const MAX_TIMERS: usize = 128;

/// Callback invoked when a timer expires. Runs in interrupt context.
type Callback = Box<dyn FnMut() + Send + 'static>;

/// Identifies a pending timer; pass it to [`cancel`] (from any CPU).
///
/// The handle becomes stale when a one-shot timer fires or the timer is
/// canceled. Calling [`cancel`] with a stale handle is harmless.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerHandle {
    /// The CPU whose table holds the timer.
    cpu: u8,
    slot: u16,
    generation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerError {
    /// [`init`] has not succeeded yet.
    NotReady,
    /// [`init`] already ran.
    AlreadyInitialized,
    /// The interrupt service has no controller to deliver the timer interrupt.
    NoInterruptController,
    /// This machine has no usable event timer.
    NoEventSource,
    /// [`MAX_TIMERS`] timers are already pending on this CPU.
    Full,
    /// A periodic timer needs an interval greater than zero.
    InvalidInterval,
    /// The interrupt service refused the timer's interrupt line.
    Interrupt(IrqError),
}

impl_error!(TimerError {
    Self::NotReady => "the timer service is not ready",
    Self::AlreadyInitialized => "the timer service is already initialized",
    Self::NoInterruptController => "no interrupt controller for the timer interrupt",
    Self::NoEventSource => "no usable event timer",
    Self::Full => "too many pending timers",
    Self::InvalidInterval => "a periodic timer needs a non-zero interval",
    Self::Interrupt(error) => "timer interrupt: {error}",
});

impl From<IrqError> for TimerError {
    fn from(error: IrqError) -> Self {
        Self::Interrupt(error)
    }
}

/// Counters for diagnostics; see [`stats`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerStats {
    /// Timers pending right now.
    pub pending: usize,
    /// When the hardware is armed to fire next (`now_ns` time base), if it is.
    pub armed_for_ns: Option<u64>,
    /// Timers scheduled since boot.
    pub scheduled: u64,
    /// Callbacks that have been called since boot.
    pub fired: u64,
    /// Timers removed by [`cancel`] before they fired.
    pub cancelled: u64,
    /// Timers rejected because the table was full.
    pub rejected: u64,
    /// Timer interrupts that found nothing expired yet (the hardware cannot
    /// always cover a long wait in one go, so this is normal).
    pub early_wakeups: u64,
    /// Periods skipped because a periodic timer was serviced too late.
    pub missed_periods: u64,
}

struct Entry {
    active: bool,
    deadline_ns: u64,
    /// 0 for a one-shot timer.
    interval_ns: u64,
    /// `None` while running or when the slot is free.
    callback: Option<Callback>,
    generation: u32,
}

impl Entry {
    const EMPTY: Entry = Entry { active: false, deadline_ns: 0, interval_ns: 0, callback: None, generation: 0 };
}

/// An expired timer removed from the table for execution.
struct Expired {
    slot: usize,
    generation: u32,
    callback: Callback,
    periodic: bool,
}

/// One CPU's timers and the state of its hardware timer. Everything is zero
/// when empty, so the tables live in `.bss`.
struct Table {
    entries: [Entry; MAX_TIMERS],
    /// Whether the hardware is armed, for the deadline in `armed_for`.
    armed: bool,
    armed_for: u64,
    next_generation: u32,
    scheduled: u64,
    fired: u64,
    cancelled: u64,
    rejected: u64,
    early_wakeups: u64,
    missed_periods: u64,
}

impl Table {
    const fn new() -> Self {
        Self {
            entries: [const { Entry::EMPTY }; MAX_TIMERS],
            armed: false,
            armed_for: 0,
            next_generation: 0,
            scheduled: 0,
            fired: 0,
            cancelled: 0,
            rejected: 0,
            early_wakeups: 0,
            missed_periods: 0,
        }
    }

    fn insert(&mut self, cpu: usize, deadline_ns: u64, interval_ns: u64, callback: Callback) -> Result<TimerHandle, (TimerError, Callback)> {
        let Some(slot) = self.entries.iter().position(|entry| !entry.active) else {
            self.rejected += 1;
            return Err((TimerError::Full, callback));
        };
        self.next_generation = self.next_generation.wrapping_add(1);
        self.entries[slot] = Entry {
            active: true,
            deadline_ns,
            interval_ns,
            callback: Some(callback),
            generation: self.next_generation,
        };
        self.scheduled += 1;
        Ok(TimerHandle { cpu: cpu as u8, slot: slot as u16, generation: self.next_generation })
    }

    fn earliest(&self) -> Option<u64> {
        self.entries.iter().filter(|entry| entry.active).map(|entry| entry.deadline_ns).min()
    }

    fn pending(&self) -> usize {
        self.entries.iter().filter(|entry| entry.active).count()
    }

    /// Points the hardware at the earliest deadline. Only the CPU that owns
    /// the table may call this: it programs that CPU's own timer.
    fn sync_hardware(&mut self) {
        match self.earliest() {
            Some(deadline) if !self.armed || deadline != self.armed_for => {
                backend::arm(deadline);
                self.armed = true;
                self.armed_for = deadline;
            }
            Some(_) => {}
            None => {
                if self.armed {
                    backend::disarm();
                    self.armed = false;
                }
            }
        }
    }

    /// Takes the earliest expired timer for execution.
    ///
    /// Periodic timers remain pending without a callback until [`give_back`].
    fn take_expired(&mut self, now_ns: u64) -> Option<Expired> {
        let slot = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.active && entry.callback.is_some() && entry.deadline_ns <= now_ns)
            .min_by_key(|(_, entry)| entry.deadline_ns)
            .map(|(slot, _)| slot)?;

        let entry = &mut self.entries[slot];
        let callback = entry.callback.take()?;
        let generation = entry.generation;
        let periodic = entry.interval_ns != 0;

        if !periodic {
            entry.active = false;
        } else {
            let mut next = entry.deadline_ns.saturating_add(entry.interval_ns);
            if next <= now_ns {
                // Skip missed periods rather than firing a burst to catch up.
                self.missed_periods += 1;
                next = now_ns.saturating_add(entry.interval_ns);
            }
            entry.deadline_ns = next;
        }
        self.fired += 1;
        Some(Expired { slot, generation, callback, periodic })
    }

    /// Restores a periodic callback, or returns it for dropping if canceled.
    fn give_back(&mut self, expired: Expired) -> Option<Callback> {
        let entry = &mut self.entries[expired.slot];
        if entry.active && entry.generation == expired.generation {
            entry.callback = Some(expired.callback);
            None
        } else {
            Some(expired.callback)
        }
    }
}

/// Indexed by CPU number.
static TABLES: [IrqSpinLock<Table>; MAX_CPUS] = [const { IrqSpinLock::new(Table::new()) }; MAX_CPUS];
static READY: AtomicBool = AtomicBool::new(false);
/// The timer interrupt line, which every CPU enables for itself. Set once.
static TIMER_IRQ: StaticCell<Irq> = StaticCell::uninit();

/// The calling CPU. In a preemptible context it is only stable while a
/// [`PreemptGuard`] is held.
fn this_cpu() -> usize {
    percpu::current().map_or(0, |header| header.id())
}

/// Initializes the event timer and registers its interrupt on the boot CPU.
/// Requires an interrupt controller; enable CPU interrupts before timers can
/// fire. Other CPUs call [`init_this_cpu`].
pub fn init() -> Result<(), TimerError> {
    if READY.load(Ordering::Acquire) {
        return Err(TimerError::AlreadyInitialized);
    }
    if !interrupts::is_ready() {
        return Err(TimerError::NoInterruptController);
    }

    let irq = backend::init()?;
    // Drop the handle: the timer interrupt is never unregistered.
    interrupts::register(irq, |_irq| timer_interrupt())?;
    TIMER_IRQ.get_or_init(|| irq);
    interrupts::enable(irq)?;

    READY.store(true, Ordering::Release);
    Ok(())
}

/// Sets up the calling CPU's timer. Call once on each CPU other than the
/// boot CPU, after [`init`] and after its interrupt controller interface is
/// initialized; its timers fire once it unmasks interrupts.
pub fn init_this_cpu() -> Result<(), TimerError> {
    let irq = *TIMER_IRQ.get().ok_or(TimerError::NotReady)?;
    backend::init_this_cpu();
    // Enabling can be per-CPU (a private interrupt on the GIC).
    interrupts::enable(irq)?;
    Ok(())
}

/// Whether the event timer is initialized.
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

fn timer_interrupt() -> IrqStatus {
    on_interrupt();
    IrqStatus::Handled
}

fn on_interrupt() {
    // Interrupt context: this CPU cannot change underneath us.
    let table_lock = &TABLES[this_cpu()];

    // Disarm first; on Arm, the interrupt remains asserted until disabled.
    backend::disarm();
    let now = now_ns();

    let mut any = false;
    loop {
        // Run callbacks without the table lock.
        let next = table_lock.lock().take_expired(now);
        let Some(mut expired) = next else { break };
        any = true;
        (expired.callback)();
        if expired.periodic {
            let stale = table_lock.lock().give_back(expired);
            drop(stale);
        }
        // Drop one-shot callbacks outside the lock.
    }

    let mut table = table_lock.lock();
    if !any {
        table.early_wakeups += 1;
    }
    table.armed = false;
    table.sync_hardware();
}

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn schedule(first: Duration, interval: Duration, callback: Callback) -> Result<TimerHandle, TimerError> {
    if !is_ready() {
        return Err(TimerError::NotReady);
    }
    let deadline_ns = now_ns().saturating_add(duration_ns(first));
    // The timer belongs to this CPU, and so does the hardware that this
    // programs, so stay put until done.
    let _pin = PreemptGuard::new();
    let cpu = this_cpu();
    let mut table = TABLES[cpu].lock();
    match table.insert(cpu, deadline_ns, duration_ns(interval), callback) {
        Ok(handle) => {
            table.sync_hardware();
            Ok(handle)
        }
        Err((error, callback)) => {
            // Drop the callback outside the lock.
            drop(table);
            drop(callback);
            Err(error)
        }
    }
}

/// Calls `callback` once after `delay`, in interrupt context.
pub fn after(delay: Duration, callback: impl FnOnce() + Send + 'static) -> Result<TimerHandle, TimerError> {
    let mut callback = Some(callback);
    schedule(
        delay,
        Duration::ZERO,
        Box::new(move || {
            if let Some(callback) = callback.take() {
                callback();
            }
        }),
    )
}

/// Calls `callback` every `interval` until canceled. Missed periods are skipped;
/// the callback runs in interrupt context.
pub fn every(interval: Duration, callback: impl FnMut() + Send + 'static) -> Result<TimerHandle, TimerError> {
    if interval.is_zero() {
        return Err(TimerError::InvalidInterval);
    }
    schedule(interval, interval, Box::new(callback))
}

/// Stops a timer. Returns `true` if it was pending; `false` if it already fired
/// (for a one-shot timer) or was canceled.
///
/// May be called from any CPU. If the timer belongs to another CPU, that
/// CPU's hardware keeps its old deadline; it wakes up early at worst.
pub fn cancel(handle: TimerHandle) -> bool {
    let _pin = PreemptGuard::new();
    let Some(table_lock) = TABLES.get(handle.cpu as usize) else { return false };
    let mut table = table_lock.lock();
    let Some(entry) = table.entries.get_mut(handle.slot as usize) else { return false };
    if !entry.active || entry.generation != handle.generation {
        return false;
    }
    entry.active = false;
    // If the callback is running, it is `None` and will be dropped when it
    // returns. Otherwise, drop it after releasing the lock.
    let callback = entry.callback.take();
    table.cancelled += 1;
    // Only the owner may touch its hardware timer.
    if handle.cpu as usize == this_cpu() {
        table.sync_hardware();
    }
    drop(table);
    drop(callback);
    true
}

/// A snapshot of the timer counters, summed over all CPUs. `armed_for_ns` is
/// the calling CPU's.
pub fn stats() -> TimerStats {
    let _pin = PreemptGuard::new();
    let here = this_cpu();
    let mut total = TimerStats {
        pending: 0,
        armed_for_ns: None,
        scheduled: 0,
        fired: 0,
        cancelled: 0,
        rejected: 0,
        early_wakeups: 0,
        missed_periods: 0,
    };
    for (cpu, table_lock) in TABLES.iter().enumerate() {
        let table = table_lock.lock();
        if cpu == here {
            total.armed_for_ns = table.armed.then_some(table.armed_for);
        }
        total.pending += table.pending();
        total.scheduled += table.scheduled;
        total.fired += table.fired;
        total.cancelled += table.cancelled;
        total.rejected += table.rejected;
        total.early_wakeups += table.early_wakeups;
        total.missed_periods += table.missed_periods;
    }
    total
}

/// Sleeps for at least `duration`, blocking when possible and busy-waiting otherwise.
pub fn sleep(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    if crate::runtime::sched::sleep(duration) {
        return;
    }
    if !is_ready() || !cpu::irqs_enabled() {
        busy_wait(duration);
        return;
    }

    // The callback may still hold this flag as this call returns.
    let woke = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&woke);
    if after(duration, move || flag.store(true, Ordering::Release)).is_err() {
        busy_wait(duration);
        return;
    }

    loop {
        // Mask interrupts to avoid missing a wake-up between checking and sleeping.
        cpu::irq_disable();
        if woke.load(Ordering::Acquire) {
            cpu::irq_enable();
            return;
        }
        cpu::irq_enable_and_wait();
    }
}

fn busy_wait(duration: Duration) {
    delay_us(u64::try_from(duration.as_micros()).unwrap_or(u64::MAX));
}

/// Driver-provided one-shot event timer.
mod backend {
    use super::*;

    /// Initializes the disarmed timer and returns its IRQ.
    pub fn init() -> Result<Irq, TimerError> {
        event_source().ok_or(TimerError::NoEventSource)?.init().ok_or(TimerError::NoEventSource)
    }

    /// Prepares the calling CPU's timer.
    pub fn init_this_cpu() {
        if let Some(timer) = event_source() {
            timer.init_this_cpu();
        }
    }

    /// Arms the timer for `deadline_ns`, replacing any existing deadline. Past
    /// deadlines fire immediately.
    pub fn arm(deadline_ns: u64) {
        if let Some(timer) = event_source() {
            timer.arm(deadline_ns);
        }
    }

    /// Disarms the event timer and clears its interrupt.
    pub fn disarm() {
        if let Some(timer) = event_source() {
            timer.disarm();
        }
    }
}

/// Busy-waits for at least `ms` milliseconds.
pub fn delay_ms(ms: u64) {
    arch::timer::delay_ms(ms);
}

/// Busy-waits for at least `us` microseconds.
pub fn delay_us(us: u64) {
    arch::timer::delay_us(us);
}

/// Nanoseconds since the platform's free-running counter started.
pub fn now_ns() -> u64 {
    arch::timer::now_ns()
}
