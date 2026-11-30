//! Parsers for the HTML cards used by search, browse, and home sections.

use ito_rs::catalog::MAX_SHELF_UPDATES;
use ito_rs::models::MediaKind;
use ito_rs::models::shelf::ShelfUpdate;
use scraper::{ElementRef, Html};

use crate::entry::{self, Publication, Series};
use crate::http;
use crate::util::{attr, first_text, non_empty, selector, text};

/// Search and browse cards: `<a href="/slug" data-type data-status>` with an `h2` title.
pub fn search_cards(fragment: &str) -> Vec<Series> {
    let root = Html::parse_fragment(fragment);
    root.select(&selector("a[href][data-type]"))
        .filter_map(search_card)
        .collect()
}

fn search_card(link: ElementRef<'_>) -> Option<Series> {
    let slug = entry::slug_from_href(attr(link, "href")?)?;
    let title = first_text(link, "h2")?;
    let site_type = attr(link, "data-type")?.trim().to_ascii_lowercase();
    let mut series = Series::new(slug, title, entry::kind_for_type(&site_type));
    series.cover = cover_of(link);
    series.synopsis = first_text(link, "p.text-xs");
    series.status = publication_of(attr(link, "data-status"));
    series.authors = authors_of(link);
    series.site_type = non_empty(site_type);
    Some(series)
}

/// Featured slides from the home page: `#featured-slider a[data-slide-card]`.
pub fn featured_cards(fragment: &str) -> Vec<Series> {
    slides(fragment, "#featured-slider a[data-slide-card]")
}

/// Slide cards used by the trending and most-reviewed home sections.
pub fn slide_cards(fragment: &str) -> Vec<Series> {
    slides(fragment, "a[data-slide-card]")
}

fn slides(fragment: &str, css: &str) -> Vec<Series> {
    let root = Html::parse_fragment(fragment);
    let series = root.select(&selector(css)).filter_map(slide_card).collect();
    entry::dedupe_by_slug(series)
}

fn slide_card(link: ElementRef<'_>) -> Option<Series> {
    let slug = entry::slug_from_href(attr(link, "href")?)?;
    // Featured slides use an `h3`; the trending and most-reviewed cards carry the title in an attribute.
    let title = first_text(link, "h3")
        .or_else(|| attr(link, "title").and_then(|title| non_empty(title.trim().to_owned())))?;
    let mut series = Series::new(slug, title, MediaKind::Manga);
    series.cover = cover_of(link);
    // Only the featured synopsis is a `leading-relaxed` paragraph; title and rating rows are not.
    series.synopsis = first_text(link, "p.leading-relaxed");
    series.genres = link
        .select(&selector("div.mt-2 span"))
        .map(text)
        .filter(|genre| !genre.is_empty())
        .collect();
    series.rating = link
        .select(&selector("p.mt-1 span.font-semibold"))
        .next()
        .map(text)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|rating| rating.is_finite() && (0.0..=5.0).contains(rating))
        .map(|rating| rating * 2.0);
    Some(series)
}

/// Series in the recently updated list, one per series, each with its newest updates. Kinds are
/// assigned later by the caller. Locked updates are left out unless `show_locked` is set.
pub fn recent_series(fragment: &str, show_locked: bool) -> Vec<Series> {
    let root = Html::parse_fragment(fragment);
    let mut series: Vec<_> = root
        .select(&selector(".ru-card"))
        .filter_map(|row| recent_row(row, show_locked))
        .collect();
    if series.is_empty() {
        series = root
            .select(&selector("a[data-series-slug]"))
            .filter_map(|row| recent_row(row, show_locked))
            .collect();
    }
    entry::dedupe_by_slug(series)
}

fn recent_row(row: ElementRef<'_>, show_locked: bool) -> Option<Series> {
    let slug = attr(row, "data-series-slug")
        .and_then(|slug| entry::is_valid_slug(slug.trim()).then(|| slug.trim().to_owned()))
        .or_else(|| {
            row.select(&selector(".ru-title a[href]"))
                .next()
                .and_then(|link| attr(link, "href"))
                .and_then(entry::slug_from_href)
        })?;
    let title = attr(row, "data-series-title")
        .and_then(|title| non_empty(title.trim().to_owned()))
        .or_else(|| first_text(row, ".ru-title a"))?;
    let mut series = Series::new(slug, title, MediaKind::Manga);
    series.cover = attr(row, "data-ch-cover")
        .and_then(http::unwrap_cover)
        .or_else(|| cover_of(row));
    series.updates = recent_updates(row, show_locked);
    Some(series)
}

/// Update rows of one series card, newest first, capped at the shelf's limit. With `show_locked` off,
/// locked rows are dropped before the cap, so they never take a slot. A card with no update rows of its
/// own is read as a single row, so an element that carries its chapter label directly still yields it.
fn recent_updates(row: ElementRef<'_>, show_locked: bool) -> Vec<ShelfUpdate> {
    let rows: Vec<_> = row.select(&selector(".ru-row")).collect();
    let rows = if rows.is_empty() { vec![row] } else { rows };
    rows.into_iter()
        .filter(|update_row| show_locked || !is_locked(*update_row))
        .filter_map(recent_update)
        .take(MAX_SHELF_UPDATES)
        .collect()
}

fn recent_update(row: ElementRef<'_>) -> Option<ShelfUpdate> {
    let label = attr(row, "data-ch-label")
        .and_then(|label| non_empty(label.trim().to_owned()))
        .or_else(|| {
            row.select(&selector(".ru-ch"))
                .next()
                .map(text)
                .and_then(non_empty)
        });
    let number = label.as_deref().and_then(chapter_number);
    let date = row
        .select(&selector("time[datetime]"))
        .next()
        .and_then(|time| attr(time, "datetime"))
        .and_then(parse_datetime);
    if label.is_none() && number.is_none() && date.is_none() {
        return None;
    }
    let mut update = ShelfUpdate::new().locked(is_locked(row));
    if let Some(label) = label {
        update = update.title(label);
    }
    if let Some(number) = number {
        update = update.number(number);
    }
    if let Some(date) = date {
        update = update.date(date);
    }
    Some(update)
}

/// Locked rows carry `data-ch-locked="1"` and the `ru-row--paid` class.
fn is_locked(row: ElementRef<'_>) -> bool {
    attr(row, "data-ch-locked") == Some("1")
        || row.value().classes().any(|class| class == "ru-row--paid")
}

fn chapter_number(label: &str) -> Option<f64> {
    let candidate = label
        .split_whitespace()
        .find(|part| part.chars().any(|character| character.is_ascii_digit()))?
        .trim_end_matches(|character: char| !character.is_ascii_digit() && character != '.');
    let number = candidate.parse::<f64>().ok()?;
    (number.is_finite() && number >= 0.0).then_some(number)
}

fn parse_datetime(value: &str) -> Option<f64> {
    let value = value.trim();
    let (date, time) = value.split_once('T')?;
    let mut date_parts = date.split('-');
    let year_text = date_parts.next()?;
    if year_text.len() != 4 || !year_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let year = year_text.parse::<i64>().ok()?;
    let month = date_parts.next()?.parse::<i64>().ok()?;
    let day = date_parts.next()?.parse::<i64>().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 => {
            if leap_year {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day > days_in_month {
        return None;
    }
    let (clock, zone) = if let Some(clock) = time.strip_suffix('Z') {
        (clock, 0_i64)
    } else {
        let split = time
            .char_indices()
            .skip(1)
            .find(|(_, c)| *c == '+' || *c == '-');
        let (clock, offset) = split.map(|(index, _)| time.split_at(index))?;
        let sign = if offset.starts_with('-') { -1 } else { 1 };
        let mut parts = offset[1..].split(':');
        let hours = parts.next()?.parse::<i64>().ok()?;
        let minutes = parts.next()?.parse::<i64>().ok()?;
        if parts.next().is_some() || !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) {
            return None;
        }
        (clock, sign * (hours * 3600 + minutes * 60))
    };
    let mut clock_parts = clock.split(':');
    let hour = clock_parts.next()?.parse::<i64>().ok()?;
    let minute = clock_parts.next()?.parse::<i64>().ok()?;
    let second = clock_parts.next()?.parse::<f64>().ok()?;
    if clock_parts.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0.0..60.0).contains(&second)
    {
        return None;
    }
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let adjusted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * adjusted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some((days * 86_400 + hour * 3600 + minute * 60 - zone) as f64 + second)
}

/// Full-size cover from the first image that carries a recognised CDN or proxy URL.
fn cover_of(scope: ElementRef<'_>) -> Option<String> {
    scope.select(&selector("img")).find_map(|img| {
        attr(img, "data-src")
            .or_else(|| attr(img, "src"))
            .and_then(http::unwrap_cover)
    })
}

fn publication_of(label: Option<&str>) -> Publication {
    label.map_or(Publication::Unknown, Publication::from_label)
}

/// Authors from the `Author:` row of a card, split on the site's `|` separator.
fn authors_of(scope: ElementRef<'_>) -> Vec<String> {
    labeled_value(scope, "Author")
        .map(|value| {
            value
                .split('|')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Text of the element after a label, for `<div><span>Label:</span> <span>value</span></div>` rows.
pub fn labeled_value(scope: ElementRef<'_>, label: &str) -> Option<String> {
    scope.select(&selector("span, div")).find_map(|element| {
        if text(element).trim_end_matches(':').trim() != label {
            return None;
        }
        element
            .next_siblings()
            .find_map(ElementRef::wrap)
            .and_then(|value| non_empty(text(value)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH_CARD: &str = r#"
        <a href="/nano-machine" data-type="manhwa" data-status="ongoing" class="card">
          <img data-src="https://wsrv.nl/?url=cdn.meowing.org/uploads/abc123.avif&amp;w=20&amp;q=1" src="data:image/gif;base64,R0lGOD">
          <h2 class="text-sm">  Nano   Machine </h2>
          <div class="text-xs"><div><span>Author:</span> <span>SHERPA | Hokuyuki Mai |</span></div></div>
          <p class="text-xs">A short synopsis.</p>
        </a>
        <a href="/tale" data-type="novel" data-status="completed"><h2>Tale</h2></a>
        <a href="/nope" data-type="manga"></a>
    "#;

    #[test]
    fn search_cards_read_identity_cover_status_and_authors() {
        let cards = search_cards(SEARCH_CARD);
        assert_eq!(cards.len(), 2, "a card without a title is skipped");
        let first = &cards[0];
        assert_eq!(first.slug, "nano-machine");
        assert_eq!(first.title, "Nano Machine");
        assert_eq!(first.kind, MediaKind::Manga);
        assert_eq!(first.site_type.as_deref(), Some("manhwa"));
        assert_eq!(
            first.cover.as_deref(),
            Some("https://cdn.meowing.org/uploads/abc123.avif")
        );
        assert!(matches!(first.status, Publication::Ongoing));
        assert_eq!(
            first.authors,
            vec!["SHERPA".to_owned(), "Hokuyuki Mai".to_owned()]
        );
        assert_eq!(first.synopsis.as_deref(), Some("A short synopsis."));
        assert_eq!(cards[1].kind, MediaKind::Novel);
        assert!(matches!(cards[1].status, Publication::Completed));
    }

    #[test]
    fn slides_use_title_attribute_when_no_heading() {
        let html = r#"
            <div id="featured-slider">
              <a href="/featured-one" data-slide-card><h3>Featured One</h3><p class="text-xs text-white/60 mt-1.5 leading-relaxed line-clamp-2">Synopsis.</p>
                <div class="mt-2"><span>Action</span><span>Drama</span></div></a>
            </div>
            <a href="/trend-one" data-slide-card title=" Trend One "></a>
            <a href="/trend-one" data-slide-card title="Trend One"></a>
        "#;
        let featured = featured_cards(html);
        assert_eq!(featured.len(), 1);
        assert_eq!(featured[0].title, "Featured One");
        assert_eq!(
            featured[0].genres,
            vec!["Action".to_owned(), "Drama".to_owned()]
        );
        assert_eq!(featured[0].synopsis.as_deref(), Some("Synopsis."));

        let trending = slide_cards(html);
        let titles: Vec<&str> = trending.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, vec!["Featured One", "Trend One"]);
    }

    #[test]
    fn trending_cards_do_not_take_their_title_as_synopsis() {
        let cards = slide_cards(
            r#"
            <a href="/choking-on-love" data-slide-card title="Choking on Love"
                class="group block shrink-0 snap-start" style="width:146px;">
                <div class="relative rounded-xl overflow-hidden">
                    <img alt="Choking on Love" src="https://wsrv.nl/?url=cdn.meowing.org/uploads/vuYT2wuqNOD">
                </div>
                <p class="mt-2 text-xs font-semibold text-white/80 leading-tight">
                    Choking on Love
                </p>
            </a>
        "#,
        );
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].title, "Choking on Love");
        assert_eq!(cards[0].synopsis, None);
    }

    #[test]
    fn slide_cards_keep_only_explicit_site_ratings() {
        let cards = slide_cards(
            r#"
            <a href="/rated" data-slide-card title="Rated">
              <p class="mt-1"><span><span class="font-semibold">4.375</span><span>(4)</span></span></p>
            </a>
            <a href="/unrated" data-slide-card title="Unrated"></a>
            <a href="/maximum" data-slide-card title="Maximum">
              <p class="mt-1"><span class="font-semibold">5.0</span></p>
            </a>
            <a href="/invalid" data-slide-card title="Invalid">
              <p class="mt-1"><span class="font-semibold">5.5</span></p>
            </a>
        "#,
        );
        assert_eq!(cards[0].rating, Some(8.75));
        assert_eq!(cards[1].rating, None);
        assert_eq!(cards[2].rating, Some(10.0));
        assert_eq!(cards[3].rating, None);
    }

    #[test]
    fn recent_rows_dedupe_by_series_slug() {
        let html = r#"
            <a href="/chapter-1" data-series-slug="one" data-series-title="One" data-ch-cover="https://wsrv.nl/?url=cdn.meowing.org/uploads/c1.avif"></a>
            <a href="/chapter-2" data-series-slug="one" data-series-title="One"></a>
            <a href="/chapter-3" data-series-slug="bad/slug" data-series-title="Bad"></a>
        "#;
        let series = recent_series(html, false);
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].slug, "one");
        assert_eq!(
            series[0].cover.as_deref(),
            Some("https://cdn.meowing.org/uploads/c1.avif")
        );
    }

    /// Recent card with five free rows, newest first, as the site lists them.
    const FIVE_FREE_ROWS: &str = r#"
        <article class="ru-card">
          <h2 class="ru-title"><a href="/one">Café Étoile</a></h2>
          <div class="ru-list">
            <a class="ru-row" href="/one-chapter-18"><span class="ru-ch">Chapter 18</span><time class="ru-time" datetime="2026-11-29T16:54:51+00:00">52s ago</time></a>
            <a class="ru-row" href="/one-chapter-17"><span class="ru-ch">Chapter 17</span><time class="ru-time" datetime="2026-11-28T13:06:11+00:00">1d ago</time></a>
            <a class="ru-row" href="/one-chapter-16"><span class="ru-ch">Chapter 16</span><time class="ru-time" datetime="2026-11-28T13:05:41+00:00">1d ago</time></a>
            <a class="ru-row" href="/one-chapter-15"><span class="ru-ch">Chapter 15</span><time class="ru-time" datetime="2026-11-28T13:13:15+00:00">1d ago</time></a>
            <a class="ru-row" href="/one-chapter-14"><span class="ru-ch">Chapter 14</span><time class="ru-time" datetime="2026-11-28T20:18:57+00:00">20h ago</time></a>
          </div>
        </article>
    "#;

    #[test]
    fn recent_cards_keep_the_newest_four_updates_in_order() {
        let series = recent_series(FIVE_FREE_ROWS, false);
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].title, "Café Étoile");
        let updates = &series[0].updates;
        let titles: Vec<_> = updates
            .iter()
            .map(|update| update.title.as_deref())
            .collect();
        assert_eq!(
            titles,
            [
                Some("Chapter 18"),
                Some("Chapter 17"),
                Some("Chapter 16"),
                Some("Chapter 15"),
            ]
        );
        assert_eq!(updates[0].number, Some(18.0));
        assert_eq!(updates[0].date, Some(1_795_971_291.0));
        assert_eq!(updates[3].number, Some(15.0));
        assert_eq!(updates[3].date, Some(1_795_871_595.0));
        assert!(updates.iter().all(|update| !update.locked));
    }

    #[test]
    fn recent_rows_keep_fractional_numbers_and_leave_missing_values_empty() {
        let series = recent_series(
            r#"
            <a data-series-slug="unrelated" data-series-title="Not a recent card" data-ch-label="Chapter 999"></a>
            <article class="ru-card">
              <h2 class="ru-title"><a href="/one">Café Étoile</a></h2>
              <div class="ru-list">
                <a class="ru-row" href="/one-chapter-12-5"><span class="ru-ch">Chapter 12.5</span></a>
              </div>
            </article>
            <article class="ru-card"><h2 class="ru-title"><a href="/bare">Bare</a></h2></article>
        "#,
            false,
        );
        assert_eq!(series.len(), 2);
        assert_eq!(series[0].updates.len(), 1);
        assert_eq!(series[0].updates[0].title.as_deref(), Some("Chapter 12.5"));
        assert_eq!(series[0].updates[0].number, Some(12.5));
        assert_eq!(series[0].updates[0].date, None);
        assert!(series[1].updates.is_empty());
    }

    #[test]
    fn locked_updates_are_hidden_unless_shown_and_marked_when_shown() {
        let html = r#"
            <article class="ru-card">
              <h2 class="ru-title"><a href="/exhausted">The Exhausted Saint</a></h2>
              <div class="ru-list">
                <a class="ru-row ru-row--paid" href="/exhausted-chapter-8" data-ch-locked="1" data-ch-label="chapter 8"><span class="ru-ch">chapter 8</span></a>
                <a class="ru-row ru-row--paid" href="/exhausted-chapter-7" data-ch-locked="1" data-ch-label="chapter 7"><span class="ru-ch">chapter 7</span></a>
                <div class="ru-sep" role="separator"><span>Free</span></div>
                <a class="ru-row" href="/exhausted-chapter-6"><span class="ru-ch">Chapter 6</span><time class="ru-time" datetime="2026-11-29T16:23:37+00:00">32m ago</time></a>
                <a class="ru-row" href="/exhausted-chapter-5"><span class="ru-ch">Chapter 5</span><time class="ru-time" datetime="2026-11-29T16:23:35+00:00">32m ago</time></a>
                <a class="ru-row" href="/exhausted-chapter-4"><span class="ru-ch">Chapter 4</span><time class="ru-time" datetime="2026-11-29T16:33:07+00:00">22m ago</time></a>
                <a class="ru-row" href="/exhausted-chapter-3"><span class="ru-ch">Chapter 3</span><time class="ru-time" datetime="2025-08-09T14:04:21+00:00">Aug 9, 2025</time></a>
              </div>
            </article>
        "#;

        // Hidden by default: the two locked rows are skipped and four free rows still fill the shelf.
        let hidden = recent_series(html, false);
        let titles: Vec<_> = hidden[0]
            .updates
            .iter()
            .map(|update| update.title.as_deref())
            .collect();
        assert_eq!(
            titles,
            [
                Some("Chapter 6"),
                Some("Chapter 5"),
                Some("Chapter 4"),
                Some("Chapter 3"),
            ]
        );
        assert!(hidden[0].updates.iter().all(|update| !update.locked));

        // Shown: locked rows keep their place, are flagged, and carry no date since the site omits it.
        let shown = recent_series(html, true);
        let updates = &shown[0].updates;
        let numbers: Vec<_> = updates.iter().map(|update| update.number).collect();
        assert_eq!(numbers, [Some(8.0), Some(7.0), Some(6.0), Some(5.0)]);
        let locked: Vec<_> = updates.iter().map(|update| update.locked).collect();
        assert_eq!(locked, [true, true, false, false]);
        assert_eq!(updates[0].title.as_deref(), Some("chapter 8"));
        assert_eq!(updates[0].date, None);
        assert_eq!(updates[2].date, Some(1_795_969_417.0));
    }

    #[test]
    fn absolute_timestamps_normalize_timezone_offsets() {
        assert_eq!(
            parse_datetime("2026-11-29T16:54:51+00:00"),
            parse_datetime("2026-11-29T18:54:51+02:00")
        );
        assert_eq!(parse_datetime("not-a-date"), None);
        for invalid in [
            "2026-02-30T12:00:00Z",
            "2026-11-29T24:00:00Z",
            "2026-11-29T12:00:00+24:00",
            "9223372036854775807-01-01T00:00:00Z",
        ] {
            assert_eq!(parse_datetime(invalid), None, "{invalid}");
        }
    }
}
