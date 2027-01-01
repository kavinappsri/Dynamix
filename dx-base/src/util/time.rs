//! Calendar time, in UTC.

use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    /// From 1.
    pub month: u8,
    /// From 1.
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    /// Seconds since 1970 to a date.
    pub fn from_unix(seconds: u64) -> DateTime {
        let (days, of_day) = (seconds / 86_400, seconds % 86_400);
        // Count in 400-year eras of years starting in March, which puts the
        // leap day last.
        let from_march = days + 719_468;
        let era = from_march / 146_097;
        let of_era = from_march % 146_097;
        let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_from_march = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
        let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
        let year = year_of_era + era * 400 + u64::from(month <= 2);
        DateTime {
            year: year.min(u64::from(u16::MAX)) as u16,
            month: month as u8,
            day: day as u8,
            hour: (of_day / 3600) as u8,
            minute: (of_day / 60 % 60) as u8,
            second: (of_day % 60) as u8,
        }
    }

    /// Seconds since 1970, or `None` if a field is out of range.
    pub fn to_unix(self) -> Option<u64> {
        let DateTime { year, month, day, hour, minute, second } = self;
        if year < 1970 || !(1..=12).contains(&month) || day == 0 || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let year_from_march = u64::from(year) - u64::from(month <= 2);
        let era = year_from_march / 400;
        let year_of_era = year_from_march % 400;
        let month_from_march = (u64::from(month) + 9) % 12;
        let day_of_year = (153 * month_from_march + 2) / 5 + u64::from(day) - 1;
        let of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era * 146_097 + of_era - 719_468;
        let seconds = days * 86_400 + u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second);
        // A day past the end of its month would come back as another date.
        (DateTime::from_unix(seconds) == self).then_some(seconds)
    }

    /// Decodes the registers of a PC's CMOS clock, given as second, minute,
    /// hour, day, month and two-digit year, with status register B.
    pub fn from_cmos(registers: [u8; 6], status_b: u8) -> Option<DateTime> {
        const BINARY: u8 = 1 << 2;
        const HOUR_24: u8 = 1 << 1;
        const PM: u8 = 0x80;
        let decode = |value: u8| {
            if status_b & BINARY != 0 {
                Some(value)
            } else {
                (value & 0x0f <= 9 && value >> 4 <= 9).then(|| (value >> 4) * 10 + (value & 0x0f))
            }
        };
        let [second, minute, hour, day, month, year] = registers;
        let mut hours = decode(hour & !PM)?;
        if status_b & HOUR_24 == 0 {
            // 12 AM is midnight and 12 PM is noon.
            hours = hours % 12 + if hour & PM != 0 { 12 } else { 0 };
        }
        let date = DateTime {
            year: 2000 + u16::from(decode(year)?),
            month: decode(month)?,
            day: decode(day)?,
            hour: hours,
            minute: decode(minute)?,
            second: decode(second)?,
        };
        date.to_unix().map(|_| date)
    }
}

impl fmt::Display for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let DateTime { year, month, day, hour, minute, second } = *self;
        write!(f, "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
    }
}
