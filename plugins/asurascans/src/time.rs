//! The site's timestamps as seconds since the Unix epoch, which is what Ito stores for chapter
//! dates.

/// Parses `YYYY-MM-DDTHH:MM:SS`, optionally with fractional seconds, followed by `Z`. The site
/// writes every timestamp that way, for example `2026-11-28T13:53:11.827344Z` and
/// `2025-05-10T15:37:58Z`. Anything else, including an impossible date, is `None`.
pub fn parse_iso(text: &str) -> Option<f64> {
    let (date, clock) = text.trim().strip_suffix('Z')?.split_once('T')?;
    let mut date = date.split('-');
    let year: i64 = digits(date.next()?, 4)?;
    let month: i64 = digits(date.next()?, 2)?;
    let day: i64 = digits(date.next()?, 2)?;
    if date.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
    {
        return None;
    }
    let mut clock = clock.split(':');
    let hour: i64 = digits(clock.next()?, 2)?;
    let minute: i64 = digits(clock.next()?, 2)?;
    let seconds = clock.next()?;
    if clock.next().is_some() || hour > 23 || minute > 59 {
        return None;
    }
    let (whole, fraction) = match seconds.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (seconds, None),
    };
    let second: i64 = digits(whole, 2)?;
    if second > 59 {
        return None;
    }
    let fraction = match fraction {
        Some(places) if !places.is_empty() && places.bytes().all(|b| b.is_ascii_digit()) => {
            format!("0.{places}").parse::<f64>().ok()?
        }
        Some(_) => return None,
        None => 0.0,
    };
    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + hour * 3_600 + minute * 60 + second) as f64 + fraction)
}

/// A number written with exactly `width` ASCII digits.
fn digits(text: &str, width: usize) -> Option<i64> {
    (text.len() == width && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the given proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sites_timestamp_forms_parse_to_epoch_seconds() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_iso("2025-05-10T15:37:58Z"), Some(1_746_891_478.0));
        // Fractions of a second are kept, at any of the lengths the site writes.
        let milli = parse_iso("2026-11-10T19:09:13.777Z").expect("milliseconds parse");
        assert!((milli - 1_794_337_753.777).abs() < 1e-3, "{milli}");
        let micro = parse_iso("2026-11-28T13:53:11.827344Z").expect("microseconds parse");
        assert!((micro - 1_795_873_991.827_344).abs() < 1e-3, "{micro}");
    }

    #[test]
    fn leap_days_and_the_month_boundaries_are_exact() {
        assert_eq!(parse_iso("2024-02-29T00:00:00Z"), Some(1_709_164_800.0));
        assert_eq!(parse_iso("2025-02-29T00:00:00Z"), None);
        assert_eq!(parse_iso("2100-02-29T00:00:00Z"), None);
        assert_eq!(parse_iso("2000-02-29T00:00:00Z"), Some(951_782_400.0));
        assert_eq!(parse_iso("2026-04-31T00:00:00Z"), None);
        assert_eq!(
            parse_iso("2026-03-01T00:00:00Z").zip(parse_iso("2026-02-28T00:00:00Z")),
            Some((1_772_323_200.0, 1_772_236_800.0))
        );
    }

    #[test]
    fn anything_but_the_sites_form_is_rejected() {
        for bad in [
            "",
            "yesterday",
            "2 days ago",
            "2026-11-28",
            "2026-11-28T13:53:11",
            "2026-11-28T13:53:11+02:00",
            "2026-13-01T00:00:00Z",
            "2026-11-28T24:00:00Z",
            "2026-11-28T13:60:00Z",
            "2026-11-28T13:53:60Z",
            "2026-11-28T13:53:11.Z",
            "2026-11-28T13:53:11.12x4Z",
            "26-11-28T13:53:11Z",
        ] {
            assert_eq!(parse_iso(bad), None, "{bad}");
        }
    }
}
