//! Busy-waits, the clock, and interrupt-driven timers.
//!
//! * [`delay_us`] / [`delay_ms`] spin on the free-running counter. They work
//!   anywhere (early boot, interrupts masked) but burn the core.
//! * [`sleep`] halts the core until a timer interrupt wakes it. It needs
//!   [`init`] to have run and interrupts to be enabled, and quietly falls back
//!   to a busy-wait when they are not.
//! * [`after`] / [`every`] call a closure once, or repeatedly, when a
//!   deadline passes.
//!
//! # Not done yet
//!
//! The table and the hardware arming are for the boot core only. With more
//! cores every core needs its own table and event timer (both backends are
//! per-core hardware already), and [`cancel`] will have to wait for a callback
//! that is running on another core.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use crate::util::error::impl_error;

use crate::arch::{self, cpu};
use crate::device::class::event_timer;
use crate::runtime::interrupts::{self, Irq, IrqError, IrqStatus};
use crate::util::sync::IrqSpinLock;

/// Timers that can be pending at once.
pub const MAX_TIMERS: usize = 128;

/// What a timer calls when it expires. Runs in interrupt context.
type Callback = Box<dyn FnMut() + Send + 'static>;

/// Names one pending timer; pass to [`cancel`].
///
/// A handle goes stale once its timer has fired (one-shot) or been canceled,
/// and [`cancel`] on a stale handle is harmless.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerHandle {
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
    /// [`MAX_TIMERS`] timers are already pending.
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
    /// Timers started since boot.
    pub scheduled: u64,
    /// Callbacks that have been called since boot.
    pub fired: u64,
    /// Timers removed by [`cancel`] before they fired.
    pub cancelled: u64,
    /// Timers refused because the table was full.
    pub rejected: u64,
    /// Timer interrupts that found nothing expired yet (the hardware cannot
    /// always cover a long wait in one go, so this is normal).
    pub early_wakeups: u64,
    /// Periods a periodic timer skipped because it was serviced too late.
    pub missed_periods: u64,
}

struct Entry {
    /// Whether the slot holds a pending timer. A free slot is not `active`.
    active: bool,
    deadline_ns: u64,
    /// 0 for a one-shot timer.
    interval_ns: u64,
    /// `None` while the callback is running (it is taken out so it can run
    /// without the table lock), and for a free slot.
    callback: Option<Callback>,
    generation: u32,
}

impl Entry {
    const EMPTY: Entry = Entry { active: false, deadline_ns: 0, interval_ns: 0, callback: None, generation: 0 };
}

/// An expired timer, taken out of the table to be run.
struct Expired {
    slot: usize,
    generation: u32,
    callback: Callback,
    /// A periodic timer's callback goes back into its entry afterwards.
    periodic: bool,
}

const NOT_ARMED: u64 = u64::MAX;

struct Table {
    entries: [Entry; MAX_TIMERS],
    /// The deadline the hardware is armed for, or [`NOT_ARMED`].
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
            armed_for: NOT_ARMED,
            next_generation: 0,
            scheduled: 0,
            fired: 0,
            cancelled: 0,
            rejected: 0,
            early_wakeups: 0,
            missed_periods: 0,
        }
    }

    fn insert(&mut self, deadline_ns: u64, interval_ns: u64, callback: Callback) -> Result<TimerHandle, (TimerError, Callback)> {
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
        Ok(TimerHandle { slot: slot as u16, generation: self.next_generation })
    }

    fn earliest(&self) -> Option<u64> {
        self.entries.iter().filter(|entry| entry.active).map(|entry| entry.deadline_ns).min()
    }

    fn pending(&self) -> usize {
        self.entries.iter().filter(|entry| entry.active).count()
    }

    /// Makes the hardware match the table: armed for the earliest deadline,
    /// or off when nothing is pending.
    fn sync_hardware(&mut self) {
        match self.earliest() {
            Some(deadline) if deadline != self.armed_for => {
                backend::arm(deadline);
                self.armed_for = deadline;
            }
            Some(_) => {}
            None => {
                if self.armed_for != NOT_ARMED {
                    backend::disarm();
                    self.armed_for = NOT_ARMED;
                }
            }
        }
    }

    /// Takes the oldest expired timer: frees it (one-shot) or moves its
    /// deadline forward (periodic), and returns what to call.
    ///
    /// A periodic timer stays in the table while its callback runs, but
    /// without the callback, so it is not picked again until
    /// [`give_back`](Self::give_back).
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
                // Serviced so late that whole periods went by: skip them
                // instead of firing a burst to catch up.
                self.missed_periods += 1;
                next = now_ns.saturating_add(entry.interval_ns);
            }
            entry.deadline_ns = next;
        }
        self.fired += 1;
        Some(Expired { slot, generation, callback, periodic })
    }

    /// Puts a periodic timer's callback back after it ran. Returns it if the
    /// timer was canceled meanwhile, for the caller to drop outside the lock.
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

static TABLE: IrqSpinLock<Table> = IrqSpinLock::new(Table::new());
static READY: AtomicBool = AtomicBool::new(false);

// -------------------------------- Bring Up --------------------------------

/// Sets up the event timer and hooks its interrupt. Needs the interrupt
/// service ([`interrupts::init`]) to have found a controller. Interrupts must
/// still be enabled on the CPU ([`cpu::irq_enable`]) before any timer fires.
pub fn init() -> Result<(), TimerError> {
    if READY.load(Ordering::Acquire) {
        return Err(TimerError::AlreadyInitialized);
    }
    if !interrupts::is_ready() {
        return Err(TimerError::NoInterruptController);
    }

    let irq = backend::init()?;
    // The handle is dropped on purpose: the timer interrupt is never unhooked.
    interrupts::register(irq, |_irq| timer_interrupt())?;
    interrupts::enable(irq)?;

    READY.store(true, Ordering::Release);
    Ok(())
}

/// Whether [`init`] has succeeded, i.e. whether [`after`] and [`sleep`] can
/// use the event timer.
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

fn timer_interrupt() -> IrqStatus {
    on_interrupt();
    IrqStatus::Handled
}

fn on_interrupt() {
    // Silence the hardware first: on ARM the timer's line stays asserted
    // until it is disabled.
    backend::disarm();
    let now = now_ns();

    let mut any = false;
    loop {
        // The lock is not held while the callback runs.
        let next = TABLE.lock().take_expired(now);
        let Some(mut expired) = next else { break };
        any = true;
        (expired.callback)();
        if expired.periodic {
            let stale = TABLE.lock().give_back(expired);
            drop(stale);
        }
        // A one-shot callback is dropped here, outside the lock.
    }

    let mut table = TABLE.lock();
    if !any {
        table.early_wakeups += 1;
    }
    // The hardware was just disarmed, whatever the table believed.
    table.armed_for = NOT_ARMED;
    table.sync_hardware();
}

// -------------------------------- Timers --------------------------------

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn schedule(first: Duration, interval: Duration, callback: Callback) -> Result<TimerHandle, TimerError> {
    if !is_ready() {
        return Err(TimerError::NotReady);
    }
    let deadline_ns = now_ns().saturating_add(duration_ns(first));
    let mut table = TABLE.lock();
    match table.insert(deadline_ns, duration_ns(interval), callback) {
        Ok(handle) => {
            table.sync_hardware();
            Ok(handle)
        }
        Err((error, callback)) => {
            // The callback's destructor runs outside the lock.
            drop(table);
            drop(callback);
            Err(error)
        }
    }
}

/// Calls `callback` once, `delay` from now (a little later, never earlier).
/// It runs in interrupt context, so it must be short.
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

/// Calls `callback` every `interval`, the first time `interval` from now,
/// until [`cancel`]led. If the callback is serviced so late that periods were
/// missed, those periods are skipped rather than made up. It runs in
/// interrupt context, so it must be short.
pub fn every(interval: Duration, callback: impl FnMut() + Send + 'static) -> Result<TimerHandle, TimerError> {
    if interval.is_zero() {
        return Err(TimerError::InvalidInterval);
    }
    schedule(interval, interval, Box::new(callback))
}

/// Stops a timer. Returns whether it was still pending: `false` means it had
/// already fired (one-shot) or been canceled.
pub fn cancel(handle: TimerHandle) -> bool {
    let mut table = TABLE.lock();
    let Some(entry) = table.entries.get_mut(handle.slot as usize) else { return false };
    if !entry.active || entry.generation != handle.generation {
        return false;
    }
    entry.active = false;
    // `None` if the callback is running right now; it is dropped when it
    // returns. Otherwise it is dropped here, once the lock is released.
    let callback = entry.callback.take();
    table.cancelled += 1;
    table.sync_hardware();
    drop(table);
    drop(callback);
    true
}

/// A snapshot of the timer table's counters.
pub fn stats() -> TimerStats {
    let table = TABLE.lock();
    TimerStats {
        pending: table.pending(),
        armed_for_ns: (table.armed_for != NOT_ARMED).then_some(table.armed_for),
        scheduled: table.scheduled,
        fired: table.fired,
        cancelled: table.cancelled,
        rejected: table.rejected,
        early_wakeups: table.early_wakeups,
        missed_periods: table.missed_periods,
    }
}

/// Sleeps for at least `duration`. A task is put to sleep and the CPU runs
/// something else meanwhile; where that is not possible (the scheduler is not
/// running, or this is an interrupt handler or masked code) the core is halted
/// instead.
pub fn sleep(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    // A task sleeps properly: the CPU runs other tasks (or idles) meanwhile.
    if crate::runtime::sched::sleep(duration) {
        return;
    }
    // Before the scheduler runs, or where blocking is not allowed (an
    // interrupt handler, masked interrupts): halt the core until the time is up.
    if !is_ready() || !cpu::irqs_enabled() {
        busy_wait(duration);
        return;
    }

    // Shared with the timer callback, which may outlive this call if the
    // timer fires just as it returns.
    let woke = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&woke);
    if after(duration, move || flag.store(true, Ordering::Release)).is_err() {
        busy_wait(duration);
        return;
    }

    loop {
        // Masked while checking, so the wake-up cannot slip in between the
        // check and the idle: the idle re-enables interrupts atomically.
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

// -------------------------------- Hardware --------------------------------

/// The one-shot event timer a driver provided. Arming it before [`init`] has
/// run is harmless: until then no timer is armed.
mod backend {
    use super::*;

    /// Prepares the event timer, left disarmed, and returns its interrupt.
    pub fn init() -> Result<Irq, TimerError> {
        event_timer::primary().ok_or(TimerError::NoEventSource)?.init().ok_or(TimerError::NoEventSource)
    }

    /// Arms the event timer for `deadline_ns` (the [`now_ns`] time base),
    /// replacing any earlier setting. A deadline in the past fires right away.
    pub fn arm(deadline_ns: u64) {
        if let Some(timer) = event_timer::primary() {
            timer.arm(deadline_ns);
        }
    }

    /// Stops the event timer and clears its interrupt.
    pub fn disarm() {
        if let Some(timer) = event_timer::primary() {
            timer.disarm();
        }
    }
}

/// Converts nanoseconds to counter ticks at `hz`, rounding down.
pub fn ns_to_ticks(ns: u64, hz: u64) -> u64 {
    let ticks = (ns as u128 * hz as u128) / 1_000_000_000;
    u64::try_from(ticks).unwrap_or(u64::MAX)
}

// -------------------------------- Clock --------------------------------

pub fn ticks_to_ns(ticks: u64, hz: u64) -> u64 {
    if hz == 0 {
        return 0;
    }
    let secs = ticks / hz;
    let rem = ticks % hz;
    secs.wrapping_mul(1_000_000_000)
        .wrapping_add(rem * 1_000_000_000 / hz)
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
