//! ARM PrimeCell PL031 real-time clock

use dx_base::util::mmio::Mmio;
use dx_base::util::time::DateTime;

use crate::device::Device;
use crate::device::class::real_time_clock::{self, RealTimeClock};
use crate::device::driver::{Match, ProbeError};
use crate::driver;

const DATA: usize = 0x00;

struct Pl031 {
    registers: Mmio,
}

impl RealTimeClock for Pl031 {
    fn now(&self) -> Option<DateTime> {
        Some(DateTime::from_unix(u64::from(self.registers.read32(DATA))))
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    let registers = dev.mem(0)?.mmio();
    real_time_clock::register(dev, Pl031 { registers });
    Ok(())
}

driver! {
    name: "pl031",
    matches: [Match::Fdt("arm,pl031")],
    probe: probe,
}
