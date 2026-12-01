/// Novel Fire's timezone-free chapter datetimes are UTC: the live chapter timestamp
/// 2026-12-01 02:20:02 read "10 minutes ago" at HTTP Date 02:30 GMT.
pub fn datetime(value: &str) -> Option<f64> {
    let (date, clock) = value.split_once(' ')?;
    let parts: Vec<i64> = date
        .split('-')
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    let clock: Vec<i64> = clock
        .split(':')
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    let [year, month, day] = parts.as_slice() else {
        return None;
    };
    let [hour, minute, second] = clock.as_slice() else {
        return None;
    };
    timestamp(*year, *month, *day, *hour, *minute, *second)
}
fn timestamp(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> Option<f64> {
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
    if !(1..=days).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
    {
        return None;
    }
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let y = year - era * 400;
    let m = if month > 2 { month - 3 } else { month + 9 };
    let days = era * 146097 + y * 365 + y / 4 - y / 100 + (153 * m + 2) / 5 + day - 1 - 719468;
    Some((days * 86400 + hour * 3600 + minute * 60 + second) as f64)
}
pub fn http_date(value: &str) -> Option<f64> {
    let parts: Vec<_> = value.split_whitespace().collect();
    let [_, day, month, year, clock, "GMT"] = parts.as_slice() else {
        return None;
    };
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| m == month)?
        + 1;
    datetime(&format!(
        "{}-{:02}-{:02} {}",
        year,
        month,
        day.parse::<u8>().ok()?,
        clock
    ))
}
pub fn relative(value: &str, now: f64) -> Option<f64> {
    let mut parts = value.trim().strip_suffix(" ago")?.split_whitespace();
    let count = parts.next()?.parse::<u32>().ok()?;
    let multiplier = match parts.next()?.trim_end_matches('s') {
        "second" => 1,
        "minute" => 60,
        "hour" => 3600,
        "day" => 86400,
        "week" => 604800,
        _ => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(now - f64::from(count) * f64::from(multiplier))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observed_utc_and_relative_dates_agree() {
        let now = http_date("Tue, 01 Dec 2026 02:30:15 GMT").unwrap();
        let release = datetime("2026-12-01 02:20:02").unwrap();
        assert_eq!(now - release, 613.0);
        assert_eq!(relative("10 minutes ago", now), Some(now - 600.0));
        assert_eq!(datetime("1970-01-01 00:00:00"), Some(0.0));
        assert!(datetime("2026-02-29 00:00:00").is_none());
        assert!(relative("4 years ago", now).is_none());
    }
}
