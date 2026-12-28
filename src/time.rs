//! Just enough calendar arithmetic for the timestamps the stores contain.
//! All times are UTC milliseconds since 1970-01-01.

pub const DAY_MS: i64 = 86_400_000;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn digits(s: &[u8]) -> Option<i64> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}

/// Parses `YYYY-MM-DD`, or that followed by `T` or a space, `HH:MM[:SS[.fff]]`
/// and an optional `Z` or `+HH:MM` offset. No offset means UTC.
pub fn parse(text: &str) -> Option<i64> {
    let b = text.trim().as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d) = (digits(&b[..4])?, digits(&b[5..7])?, digits(&b[8..10])?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    if civil_from_days(days) != (y, m, d) {
        return None;
    }
    let mut ms = days * DAY_MS;
    let rest = &b[10..];
    if rest.is_empty() {
        return Some(ms);
    }
    if !matches!(rest[0], b'T' | b't' | b' ') || rest.len() < 6 || rest[3] != b':' {
        return None;
    }
    let (h, min) = (digits(&rest[1..3])?, digits(&rest[4..6])?);
    if h > 23 || min > 59 {
        return None;
    }
    ms += h * 3_600_000 + min * 60_000;
    let mut i = 6;
    if rest.get(i) == Some(&b':') {
        let sec = digits(rest.get(i + 1..i + 3)?)?;
        if sec > 60 {
            return None;
        }
        ms += sec * 1000;
        i += 3;
        if matches!(rest.get(i), Some(b'.' | b',')) {
            i += 1;
            let mut scale = 100;
            let start = i;
            while let Some(c) = rest.get(i).filter(|c| c.is_ascii_digit()) {
                ms += i64::from(c - b'0') * scale;
                scale /= 10;
                i += 1;
            }
            if i == start {
                return None;
            }
        }
    }
    match &rest[i..] {
        [] | [b'Z' | b'z'] => Some(ms),
        [sign @ (b'+' | b'-'), tz @ ..] => {
            let (oh, om) = match tz.len() {
                5 if tz[2] == b':' => (digits(&tz[..2])?, digits(&tz[3..])?),
                4 => (digits(&tz[..2])?, digits(&tz[2..])?),
                2 => (digits(tz)?, 0),
                _ => return None,
            };
            if oh > 23 || om > 59 {
                return None;
            }
            let offset = (oh * 60 + om) * 60_000;
            Some(if *sign == b'+' { ms - offset } else { ms + offset })
        }
        _ => None,
    }
}

/// Accepts seconds, milliseconds, microseconds or nanoseconds since 1970 and
/// tells them apart by size.
pub fn from_epoch(n: f64) -> Option<i64> {
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    let ms = if n < 1e11 {
        n * 1e3
    } else if n < 1e14 {
        n
    } else if n < 1e17 {
        n / 1e3
    } else {
        n / 1e6
    };
    (ms < 253_402_300_800_000.0).then_some(ms as i64)
}

/// `2030-01-31 09:05`
pub fn minute(ms: i64) -> String {
    let iso = iso(ms);
    iso[..iso.len() - 8].replace('T', " ")
}

/// `2030-01-31T09:05:07.123Z`
pub fn iso(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    let t = ms.rem_euclid(DAY_MS);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", t / 3_600_000, t / 60_000 % 60, t / 1000 % 60, t % 1000)
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Subtracts whole calendar months from a UTC timestamp, clamping to the last
/// day of the target month when the starting day does not exist there.
pub(crate) fn subtract_months(ms: i64, months: i64) -> i64 {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    let total = y * 12 + (m - 1) - months;
    let ny = total.div_euclid(12);
    let nm = total.rem_euclid(12) + 1;
    let max_d = match nm {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (ny.rem_euclid(4) == 0 && ny.rem_euclid(100) != 0) || ny.rem_euclid(400) == 0;
            if leap { 29 } else { 28 }
        }
        _ => unreachable!(),
    };
    days_from_civil(ny, nm, d.min(max_d)) * DAY_MS + ms.rem_euclid(DAY_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_impossible_offset_is_no_time() {
        for bad in ["+00:99", "+24:00", "-0060", "+99"] {
            assert_eq!(parse(&format!("2030-01-01T00:00{bad}")), None, "{bad}");
        }
        for good in ["+14:00", "-1130", "+05"] {
            assert!(parse(&format!("2030-01-01T00:00{good}")).is_some(), "{good}");
        }
    }
    use proptest::prelude::*;

    #[test]
    fn reads_the_shapes_the_stores_use() {
        assert_eq!(parse("1970-01-02"), Some(DAY_MS));
        assert_eq!(parse("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse("1970-01-01T02:00:00+02:00"), Some(0));
        assert_eq!(parse("1969-12-31T19:00:00-0500"), Some(0));
        assert_eq!(parse("1970-01-01 00:01"), Some(60_000));
        assert_eq!(parse("1970-01-01T00:00:00.123456789Z"), Some(123));
        for bad in [
            "",
            "today",
            "2030-13-01",
            "2030-02-30",
            "2030-01-01T25:00",
            "2030-01-01T10:00:00.Z",
            "2030-1-1",
            "2030-01-01T10:00:00 nonsense",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn epoch_units_are_told_apart() {
        let want = Some(1_893_456_000_000);
        for n in [1.893456e9, 1.893456e12, 1.893456e15, 1.893456e18] {
            assert_eq!(from_epoch(n), want);
        }
        assert_eq!(from_epoch(f64::NAN), None);
        assert_eq!(from_epoch(-1.0), None);
    }

    proptest! {
        #[test]
        fn iso_round_trips(ms in -30_000_000_000_000i64..250_000_000_000_000) {
            prop_assert_eq!(parse(&iso(ms)), Some(ms));
        }

        #[test]
        fn never_panics(s in "\\PC{0,40}") {
            let _ = parse(&s);
        }

        #[test]
        fn never_panics_near_a_date(s in "[0-9]{4}-[0-9]{2}-[0-9]{2}[T ]?[0-9:.+Zé-]{0,20}") {
            let _ = parse(&s);
        }
    }
}
