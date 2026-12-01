//! Parses Vortex's UTC ISO timestamps without host imports.
use ito_rs::catalog::MAX_ABS_DATE;

pub fn timestamp(value: &str) -> Option<f64> {
    let (date, clock) = value.strip_suffix('Z')?.split_once('T')?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    if !(0..=9999).contains(&year) {
        return None;
    }
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if date.next().is_some() || !(1..=days).contains(&day) {
        return None;
    }
    let mut clock = clock.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: f64 = clock.next()?.parse().ok()?;
    if clock.next().is_some()
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0.0..60.0).contains(&second)
    {
        return None;
    }
    // Gregorian civil date to days since Unix epoch.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let seconds = (days * 86400 + hour * 3600 + minute * 60) as f64 + second;
    (seconds.is_finite() && seconds.abs() <= MAX_ABS_DATE).then_some(seconds)
}

#[cfg(test)]
mod tests {
    use super::timestamp;
    use serde_json::json;
    #[test]
    fn observed_milliseconds_and_calendar_boundaries() {
        assert_eq!(timestamp("2026-12-01T01:03:02.810Z"), Some(1796086982.810));
        assert_eq!(timestamp("1970-01-01T00:00:00.000Z"), Some(0.0));
        assert!(timestamp("2025-02-29T00:00:00Z").is_none());
        assert!(timestamp("2026-12-01T24:03:02Z").is_none());
    }
    #[test]
    fn rejects_years_outside_iso_range_and_out_of_contract_dates() {
        assert!(timestamp("10000-01-01T00:00:00Z").is_none());
        assert!(timestamp("9223372036854775807-01-01T00:00:00Z").is_none());
        assert!(timestamp("-0001-01-01T00:00:00Z").is_none());
        assert!(timestamp("5200-01-01T00:00:00Z").is_none());
        assert!(timestamp("9999-12-31T23:59:59Z").is_none());
        assert!(timestamp("5000-01-01T00:00:00Z").is_some());
        assert_eq!(timestamp("0000-01-01T00:00:00Z"), Some(-62167219200.0));
    }
    #[test]
    fn invalid_became_free_at_falls_back_to_created_at() {
        let chapter = json!({
            "becameFreeAt": "9999-12-31T23:59:59Z",
            "createdAt": "2026-12-01T01:03:02.810Z"
        });
        assert_eq!(crate::chapter_date(&chapter), Some(1796086982.810));
    }
}
