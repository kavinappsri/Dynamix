use dx_base::util::time::DateTime;

fn date(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> DateTime {
    DateTime { year, month, day, hour, minute, second }
}

#[test]
fn unix_time_converts_both_ways() {
    for (seconds, expected) in [
        (0, date(1970, 1, 1, 0, 0, 0)),
        (951_782_400, date(2000, 2, 29, 0, 0, 0)),
        (1_798_761_599, date(2026, 12, 31, 23, 59, 59)),
        (4_107_542_400, date(2100, 3, 1, 0, 0, 0)),
    ] {
        assert_eq!(DateTime::from_unix(seconds), expected);
        assert_eq!(expected.to_unix(), Some(seconds));
    }
}

#[test]
fn impossible_dates_are_refused() {
    assert_eq!(date(2100, 2, 29, 0, 0, 0).to_unix(), None);
    assert_eq!(date(2026, 13, 1, 0, 0, 0).to_unix(), None);
}

#[test]
fn cmos_registers_are_decoded() {
    // BCD, 24-hour.
    let registers = [0x59, 0x59, 0x23, 0x31, 0x12, 0x26];
    assert_eq!(DateTime::from_cmos(registers, 0x02), Some(date(2026, 12, 31, 23, 59, 59)));
    // Binary, 12-hour: noon and midnight.
    assert_eq!(DateTime::from_cmos([0, 0, 0x8c, 1, 1, 27], 0x04).unwrap().hour, 12);
    assert_eq!(DateTime::from_cmos([0, 0, 12, 1, 1, 27], 0x04).unwrap().hour, 0);
    assert_eq!(DateTime::from_cmos([0x6a, 0, 0, 1, 1, 0x26], 0x02), None);
}
