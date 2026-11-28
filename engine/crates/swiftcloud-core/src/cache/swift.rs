//! Foundation encodings the Swift app writes into the database, reproduced bit for bit:
//! `Date` as `JSONEncoder` stores it (seconds since 2001-01-01, a JSON number),
//! and `ISO8601DateFormatter` text (`like_index.liked_at`, api-v2 dates). The hashes
//! CoreKit stores (`SHA256.hex` url hashes, `stableHash64` ids) are in `crate::hash`.

/// 2001-01-01T00:00:00Z as Unix seconds (`Date.timeIntervalSinceReferenceDate` origin).
pub const REFERENCE_DATE_UNIX: f64 = 978_307_200.0;

/// `JSONEncoder`'s default `.deferredToDate` value → Unix seconds.
pub fn unix_from_reference(reference: f64) -> f64 {
    reference + REFERENCE_DATE_UNIX
}

/// Unix seconds → what `JSONEncoder` writes for that `Date`.
pub fn reference_from_unix(unix: f64) -> f64 {
    unix - REFERENCE_DATE_UNIX
}

/// Days since 1970-01-01 for a proleptic Gregorian date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `ISO8601DateFormatter().string(from:)`: `2026-10-22T09:41:07Z` (UTC, whole seconds).
pub fn iso8601(unix: i64) -> String {
    let (days, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs % 3600 / 60, secs % 60)
}

/// `DTO.ISO8601Parser`: internet date-time with or without fractional seconds, `Z` or a
/// `±hh:mm` offset → Unix seconds.
pub fn parse_iso8601(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(r)?;
        part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok())?
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    let mut frac = 0.0;
    if let Some(r) = rest.strip_prefix('.') {
        let n = r.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        frac = format!("0.{}", &r[..n]).parse().ok()?;
        rest = &r[n..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let rb = rest.as_bytes();
            if rb.len() != 6 || !matches!(rb[0], b'+' | b'-') || rb[3] != b':' {
                return None;
            }
            let oh: i64 = rest[1..3].parse().ok()?;
            let om: i64 = rest[4..6].parse().ok()?;
            let sign = if rb[0] == b'-' { -1 } else { 1 };
            sign * (oh * 3600 + om * 60)
        }
    };
    let days = days_from_civil(y, mo as u32, d as u32);
    Some((days * 86_400 + h * 3600 + mi * 60 + sec - offset) as f64 + frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_round_trip() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_792_661_400), "2026-10-22T09:30:00Z");
        assert_eq!(parse_iso8601("2026-10-22T09:30:00Z"), Some(1_792_661_400.0));
        assert_eq!(parse_iso8601("2023-09-13T06:16:57.250Z"), Some(1_694_585_817.25));
        assert_eq!(parse_iso8601("2023-09-13T08:16:57+02:00"), Some(1_694_585_817.0));
        assert_eq!(parse_iso8601("2000-02-29T00:00:00Z"), Some(951_782_400.0));
        assert_eq!(parse_iso8601("2023-09-13 06:16:57"), None);
        assert_eq!(parse_iso8601("yesterday"), None);
        for t in [0i64, 951_782_400, 1_694_585_817, 4_102_444_800] {
            assert_eq!(parse_iso8601(&iso8601(t)), Some(t as f64));
        }
    }

    #[test]
    fn reference_dates() {
        assert_eq!(unix_from_reference(0.0), 978_307_200.0);
        assert_eq!(reference_from_unix(unix_from_reference(716_000_000.5)), 716_000_000.5);
    }
}
