//! CMOS real-time clock

use dx_arch::arch::port::{inb, outb};
use dx_arch::sync::IrqSpinLock;
use dx_base::util::time::DateTime;

use crate::device::Device;
use crate::device::class::real_time_clock::{self, RealTimeClock};
use crate::device::driver::{Match, ProbeError};
use crate::driver;

const INDEX: u16 = 0x70;
const DATA: u16 = 0x71;

/// Second, minute, hour, day, month, year.
const TIME_REGISTERS: [u8; 6] = [0x00, 0x02, 0x04, 0x07, 0x08, 0x09];
const STATUS_A: u8 = 0x0a;
const STATUS_B: u8 = 0x0b;
const UPDATE_IN_PROGRESS: u8 = 0x80;

/// Attempts at reading two matching values before giving up.
const ATTEMPTS: u32 = 10_000;

/// The lock keeps the choice of a register and its read together.
struct CmosRtc(IrqSpinLock<()>);

fn read(register: u8) -> u8 {
    // SAFETY: the fixed CMOS ports of a PC, used only under the lock. Bit 7 of
    // the index is clear, which leaves NMIs enabled.
    unsafe {
        outb(INDEX, register);
        inb(DATA)
    }
}

impl RealTimeClock for CmosRtc {
    fn now(&self) -> Option<DateTime> {
        let mut previous = None;
        for _ in 0..ATTEMPTS {
            let sample = {
                let _guard = self.0.lock();
                (read(STATUS_A) & UPDATE_IN_PROGRESS == 0).then(|| TIME_REGISTERS.map(read))
            };
            // An update may start mid-read, so two reads have to agree.
            if let Some(sample) = sample {
                if previous == Some(sample) {
                    let _guard = self.0.lock();
                    return DateTime::from_cmos(sample, read(STATUS_B));
                }
                previous = Some(sample);
            }
            core::hint::spin_loop();
        }
        None
    }
}

fn probe(dev: &'static Device) -> Result<(), ProbeError> {
    real_time_clock::register(dev, CmosRtc(IrqSpinLock::new(())));
    Ok(())
}

driver! {
    name: "cmos-rtc",
    matches: [Match::Acpi("PNP0B00")],
    probe: probe,
}
