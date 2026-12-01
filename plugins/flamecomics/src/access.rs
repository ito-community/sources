//! Which Flame Comics chapters are locked behind early access, decided the way the site's own
//! reader decides it, plus the server clock that decision needs.
//!
//! A chapter is early access when it has a price and the public cannot read it yet. The public can
//! read it when its `public_release` time has passed or, for a series on the `ROLLING_LATEST`
//! policy without a recorded release time, when it is not among the newest chapters kept back.

use serde_json::Value;

/// Chapters kept back when a rolling series does not say how many.
const DEFAULT_LOCKED_CHAPTERS: usize = 10;
/// The unlock policy that keeps the newest chapters back.
const ROLLING_LATEST: &str = "ROLLING_LATEST";

fn numeric(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

/// A whole-number percentage between 1 and 100, as the site reads `locked_chapter_percent` and
/// `locked_chapter_max`.
fn percent(value: Option<&Value>) -> Option<f64> {
    let value = numeric(value?)?.trunc();
    (value >= 1.0).then_some(value.min(100.0))
}

/// How many of the newest chapter numbers a rolling series keeps back.
fn rolling_locked_count(series: &Value, total: usize) -> usize {
    let count = series
        .get("locked_chapter_count")
        .and_then(numeric)
        .filter(|n| *n > 0.0)
        .unwrap_or(DEFAULT_LOCKED_CHAPTERS as f64);
    let Some(share) = percent(series.get("locked_chapter_percent")) else {
        return count as usize;
    };
    let wanted = count.max((total as f64 * share / 100.0).ceil());
    match percent(series.get("locked_chapter_max")) {
        Some(cap) => wanted.min(cap) as usize,
        None => wanted as usize,
    }
}

/// Chapter numbers among the newest uploads kept back by the rolling policy. The site's window
/// counts uploads before matching chapter numbers, so repeated numbers stay in that window.
pub fn rolling_locked_numbers(series: &Value, chapters: &[Value]) -> Vec<f64> {
    if series.get("unlock_policy").and_then(Value::as_str) != Some(ROLLING_LATEST) {
        return Vec::new();
    }
    let mut numbers: Vec<f64> = chapters
        .iter()
        .filter_map(|c| c.get("chapter").and_then(numeric))
        .collect();
    numbers.sort_by(|a, b| b.total_cmp(a));
    numbers.truncate(rolling_locked_count(series, chapters.len()));
    numbers
}

/// Whether a chapter is locked for a reader without an account: `Some(false)` for a free or open
/// chapter, `Some(true)` for early access, `None` when it depends on a clock the host did not
/// give (`now`).
pub fn chapter_locked(chapter: &Value, rolling: &[f64], now: Option<f64>) -> Option<bool> {
    let priced = chapter
        .get("price")
        .and_then(numeric)
        .is_some_and(|price| price > 0.0);
    if !priced {
        return Some(false);
    }
    let release = chapter
        .get("public_release")
        .and_then(numeric)
        .map(f64::floor)
        .filter(|at| *at > 0.0);
    if let Some(at) = release {
        return now.map(|now| now < at);
    }
    let number = chapter.get("chapter").and_then(numeric);
    Some(number.is_some_and(|n| rolling.contains(&n)))
}

/// Seconds since the epoch for an HTTP date such as `Mon, 30 Nov 2026 16:45:17 GMT`.
pub fn http_date(value: &str) -> Option<f64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let mut parts = value.split_once(',')?.1.split_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let month_name = parts.next()?;
    let month = MONTHS
        .iter()
        .position(|m| m.eq_ignore_ascii_case(month_name))? as i64
        + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next()?.parse().ok()?;
    if parts.next()? != "GMT"
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
        || !(1970..=2200).contains(&year)
    {
        return None;
    }
    Some((days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second) as f64)
}

/// Days from 1970-01-01 to a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chapter(number: &str, price: &str) -> Value {
        json!({"chapter": number, "price": price})
    }

    #[test]
    fn http_date_matches_the_epoch_for_a_real_server_date() {
        assert_eq!(
            http_date("Mon, 30 Nov 2026 16:45:17 GMT"),
            Some(1_796_057_117.0)
        );
        assert_eq!(http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0.0));
        assert_eq!(
            http_date("Sat, 29 Feb 2020 23:59:59 GMT"),
            Some(1_583_020_799.0)
        );
        for bad in [
            "",
            "30 Nov 2026 16:45:17 GMT",
            "Mon, 30 Foo 2026 16:45:17 GMT",
            "Mon, 30 Nov 2026 16:45:17 PST",
            "Mon, 40 Nov 2026 16:45:17 GMT",
        ] {
            assert_eq!(http_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn rolling_policy_keeps_back_the_newest_chapter_numbers() {
        // Novel 12 on the site: 86 chapters, 20 kept back, so 86 down to 67 are early access.
        let series = json!({"unlock_policy":"ROLLING_LATEST","locked_chapter_count":20,"locked_chapter_percent":10,"locked_chapter_max":null});
        let chapters: Vec<Value> = (1..=86)
            .rev()
            .map(|n| chapter(&format!("{n}.00"), "50.00"))
            .collect();
        let rolling = rolling_locked_numbers(&series, &chapters);
        assert_eq!(rolling.len(), 20);
        let locked = |n: &str| chapter_locked(&chapter(n, "50.00"), &rolling, Some(0.0));
        assert_eq!(locked("86.00"), Some(true));
        assert_eq!(locked("67.00"), Some(true));
        assert_eq!(locked("66.00"), Some(false));
        assert_eq!(locked("1.00"), Some(false));
    }

    #[test]
    fn rolling_count_grows_with_the_percentage_and_obeys_the_cap() {
        let list = |n: usize| -> Vec<Value> {
            (1..=n).map(|i| chapter(&i.to_string(), "50.00")).collect()
        };
        // 617 chapters at 8%: ceil(49.36) = 50 beats the stored count of 10.
        let big = json!({"unlock_policy":"ROLLING_LATEST","locked_chapter_count":10,"locked_chapter_percent":8});
        assert_eq!(rolling_locked_numbers(&big, &list(617)).len(), 50);
        // The cap limits the percentage-driven count.
        let capped = json!({"unlock_policy":"ROLLING_LATEST","locked_chapter_count":10,"locked_chapter_percent":8,"locked_chapter_max":30});
        assert_eq!(rolling_locked_numbers(&capped, &list(617)).len(), 30);
        // Without a percentage the stored count is final, and a missing count falls back to 10.
        let plain = json!({"unlock_policy":"ROLLING_LATEST","locked_chapter_count":70});
        assert_eq!(rolling_locked_numbers(&plain, &list(756)).len(), 70);
        let none = json!({"unlock_policy":"ROLLING_LATEST"});
        assert_eq!(rolling_locked_numbers(&none, &list(40)).len(), 10);
        // Other policies and series without one keep nothing back.
        assert!(
            rolling_locked_numbers(&json!({"unlock_policy":"DATE_DELAY"}), &list(40)).is_empty()
        );
        assert!(rolling_locked_numbers(&json!({}), &list(40)).is_empty());
    }

    #[test]
    fn recorded_release_time_overrides_the_rolling_window() {
        let rolling = vec![621.0];
        let released = json!({"chapter":"621.00","price":"50.00","public_release":1_000});
        let scheduled = json!({"chapter":"600.00","price":"50.00","public_release":3_000});
        assert_eq!(
            chapter_locked(&released, &rolling, Some(2_000.0)),
            Some(false)
        );
        assert_eq!(
            chapter_locked(&scheduled, &rolling, Some(2_000.0)),
            Some(true)
        );
        // Without a server clock the release time cannot be judged.
        assert_eq!(chapter_locked(&scheduled, &rolling, None), None);
        // A chapter with no release time is judged by the window and needs no clock.
        assert_eq!(
            chapter_locked(&chapter("621.00", "50.00"), &rolling, None),
            Some(true)
        );
    }

    #[test]
    fn free_chapters_are_never_locked() {
        let rolling = vec![5.0];
        assert_eq!(
            chapter_locked(&chapter("5.00", "0.00"), &rolling, None),
            Some(false)
        );
        assert_eq!(
            chapter_locked(&json!({"chapter":"5.00"}), &rolling, None),
            Some(false)
        );
        assert_eq!(
            chapter_locked(&json!({"chapter":"5.00","price":null}), &rolling, None),
            Some(false)
        );
    }
}
