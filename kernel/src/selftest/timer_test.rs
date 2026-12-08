//! Boot-time exercise of the interrupt-driven timers (`after` / `every` /
//! `cancel` / `sleep`). Needs `timer::init` to have succeeded and interrupts
//! to be enabled on this core.

use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;

use hal::runtime::timer;

/// How long to wait for something that should take a few milliseconds.
const PATIENCE_NS: u64 = 2_000_000_000;

static ONE_SHOT_FIRED: AtomicU32 = AtomicU32::new(0);
static PERIODIC_FIRED: AtomicU32 = AtomicU32::new(0);
static CANCELLED_FIRED: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);

/// Counts when the callback that owns it is dropped.
struct DropCounter;

impl Drop for DropCounter {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

fn wait_until(what: &'static str, done: impl Fn() -> bool) -> Result<(), &'static str> {
    let start = timer::now_ns();
    while !done() {
        if timer::now_ns().wrapping_sub(start) > PATIENCE_NS {
            return Err(what);
        }
        core::hint::spin_loop();
    }
    Ok(())
}

fn one_shot() -> Result<(), &'static str> {
    let owned = DropCounter;
    timer::after(Duration::from_millis(3), move || {
        let _owned = &owned;
        ONE_SHOT_FIRED.fetch_add(1, Ordering::Relaxed);
    })
    .map_err(|_| "could not start a one-shot timer")?;

    wait_until("the one-shot timer never fired", || ONE_SHOT_FIRED.load(Ordering::Relaxed) >= 1)?;
    // Dropped right after it ran, outside the table lock.
    wait_until("a fired one-shot callback was not dropped", || DROPPED.load(Ordering::Relaxed) == 1)?;
    if ONE_SHOT_FIRED.load(Ordering::Relaxed) != 1 {
        return Err("a one-shot timer fired more than once");
    }
    Ok(())
}

fn periodic_and_cancel() -> Result<(), &'static str> {
    let dropped_before = DROPPED.load(Ordering::Relaxed);
    let owned = DropCounter;
    let handle = timer::every(Duration::from_millis(2), move || {
        let _owned = &owned;
        PERIODIC_FIRED.fetch_add(1, Ordering::Relaxed);
    })
    .map_err(|_| "could not start a periodic timer")?;

    wait_until("the periodic timer stopped firing", || PERIODIC_FIRED.load(Ordering::Relaxed) >= 3)?;
    if DROPPED.load(Ordering::Relaxed) != dropped_before {
        return Err("a periodic callback was dropped while it was still scheduled");
    }

    if !timer::cancel(handle) {
        return Err("cancel said a pending periodic timer was not pending");
    }
    if timer::cancel(handle) {
        return Err("cancel succeeded twice on the same handle");
    }
    if DROPPED.load(Ordering::Relaxed) != dropped_before + 1 {
        return Err("cancelling a periodic timer did not drop its callback");
    }
    let fired = PERIODIC_FIRED.load(Ordering::Relaxed);
    timer::delay_ms(10);
    if PERIODIC_FIRED.load(Ordering::Relaxed) != fired {
        return Err("a cancelled periodic timer fired again");
    }
    Ok(())
}

fn cancel_before_firing() -> Result<(), &'static str> {
    let dropped_before = DROPPED.load(Ordering::Relaxed);
    let owned = DropCounter;
    let handle = timer::after(Duration::from_secs(60), move || {
        let _owned = &owned;
        CANCELLED_FIRED.fetch_add(1, Ordering::Relaxed);
    })
    .map_err(|_| "could not start a long timer")?;

    if !timer::cancel(handle) {
        return Err("cancel said a pending timer was not pending");
    }
    if DROPPED.load(Ordering::Relaxed) != dropped_before + 1 {
        return Err("cancelling a timer did not drop its callback");
    }
    if CANCELLED_FIRED.load(Ordering::Relaxed) != 0 {
        return Err("a cancelled timer fired");
    }
    Ok(())
}

fn sleeping() -> Result<(), &'static str> {
    let start = timer::now_ns();
    timer::sleep(Duration::from_millis(5));
    if timer::now_ns().wrapping_sub(start) < 5_000_000 {
        return Err("sleep returned early");
    }
    Ok(())
}

pub fn run() -> Result<(), &'static str> {
    ONE_SHOT_FIRED.store(0, Ordering::Relaxed);
    PERIODIC_FIRED.store(0, Ordering::Relaxed);
    CANCELLED_FIRED.store(0, Ordering::Relaxed);
    DROPPED.store(0, Ordering::Relaxed);

    one_shot()?;
    periodic_and_cancel()?;
    cancel_before_firing()?;
    sleeping()
}
