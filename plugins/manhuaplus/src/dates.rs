//! Dates displayed by the Madara chapter lists.

fn month(value: &str) -> Option<i64> {
    [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|m| value.to_ascii_lowercase().starts_with(m))
    .map(|i| i as i64 + 1)
}

fn midnight(year: i64, month: i64, day: i64) -> Option<f64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1800..=2200).contains(&year) || !(1..=days).contains(&day) {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    Some(((era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468) * 86400) as f64)
}

/// Absolute dates are date-only UTC; relative dates use the server's HTTP Date, never a guessed clock.
pub(super) fn parse(value: &str, now: Option<f64>) -> Option<f64> {
    let words: Vec<_> = value.split_whitespace().collect();
    if words.len() == 3 && words[2] == "ago" {
        let count: f64 = words[0].parse().ok()?;
        let seconds = match words[1].trim_end_matches('s') {
            "second" => 1.0,
            "min" | "minute" => 60.0,
            "hour" => 3600.0,
            "day" => 86400.0,
            "week" => 604800.0,
            _ => return None,
        };
        return (count.is_finite() && count >= 0.0).then_some(now? - count * seconds);
    }
    if words.len() == 3 {
        return midnight(
            words[2].parse().ok()?,
            month(words[0])?,
            words[1].trim_end_matches(',').parse().ok()?,
        );
    }
    None
}

pub(super) fn http_date(value: &str) -> Option<f64> {
    let words: Vec<_> = value.split_whitespace().collect();
    if words.len() != 6 || words[5] != "GMT" {
        return None;
    }
    let parts: Vec<i64> = words[4]
        .split(':')
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    if parts.len() != 3
        || !(0..24).contains(&parts[0])
        || !(0..60).contains(&parts[1])
        || !(0..60).contains(&parts[2])
    {
        return None;
    }
    Some(
        midnight(
            words[3].parse().ok()?,
            month(words[2])?,
            words[1].parse().ok()?,
        )? + (parts[0] * 3600 + parts[1] * 60 + parts[2]) as f64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_absolute_and_relative_formats() {
        assert_eq!(parse("January 1, 1970", None), Some(0.0));
        let now = http_date("Mon, 30 Nov 2026 12:00:00 GMT").unwrap();
        assert_eq!(parse("2 hours ago", Some(now)), Some(now - 7200.0));
        assert_eq!(parse("5 mins ago", Some(now)), Some(now - 300.0));
        assert_eq!(parse("1 min ago", Some(now)), Some(now - 60.0));
        assert_eq!(parse("3 days ago", Some(now)), Some(now - 259200.0));
        assert_eq!(parse("November 30, 2026", None), Some(now - 43200.0));
        assert_eq!(
            parse("February 29, 2024", None).unwrap() - parse("February 28, 2024", None).unwrap(),
            86400.0
        );
        assert!(parse("February 29, 2025", None).is_none());
        assert!(parse("2 hours ago", None).is_none());
        assert!(parse("unknown", Some(now)).is_none());
    }
}
