//! Wall-clock time

use dx_arch::sync::StaticCell;
use dx_base::util::time::DateTime;

/// assumed to be set to UTC.
pub trait RealTimeClock: Sync {
    /// Returns `None` if the clock holds no sensible time.
    fn now(&self) -> Option<DateTime>;
}

static CLOCK: StaticCell<&'static dyn RealTimeClock> = StaticCell::uninit();

pub fn offer_clock(clock: &'static dyn RealTimeClock) {
    CLOCK.get_or_init(|| clock);
}

pub fn now() -> Option<DateTime> {
    CLOCK.get().and_then(|clock| clock.now())
}
