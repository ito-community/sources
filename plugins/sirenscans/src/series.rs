//! Series pages and their chapter lists.

use std::collections::HashSet;

use ito_rs::Result;
use ito_rs::models::{
    CatalogCompleteness, CatalogScope, Chapter, ChapterCatalog, MediaEntry, MediaKind,
};
use scraper::{ElementRef, Html};
use serde_json::Value;

use crate::cards::labeled_value;
use crate::entry::{
    Series, Units, content_kind, entry_identity, publication_from_label, series_path,
    to_media_entry,
};
use crate::http;
use crate::settings;
use crate::util::{attr, first_text, malformed, non_empty, selector};

const JSON_LD: &str = r#"script[type="application/ld+json"]"#;

/// Loads the series page for `entry`, and its chapter list when `needs_units` is set.
pub fn media_update(entry: MediaEntry, needs_units: bool) -> Result<MediaEntry> {
    let (slug, kind) = entry_identity(&entry)?;
    let page = Html::parse_document(&http::get(&series_path(slug))?);
    let series = parse_series(&page, slug.to_owned(), kind)?;
    let units = if needs_units {
        let (uid, list_slug) = chapter_list_ids(&page)?;
        Some(load_units(&uid, &list_slug, kind)?)
    } else {
        None
    };
    Ok(to_media_entry(series, units))
}

/// Reads the series title, synopsis, status, type, genres and cover from its page.
fn parse_series(document: &Html, slug: String, kind: MediaKind) -> Result<Series> {
    let root = document.root_element();
    let title = first_text(root, "h1").ok_or_else(malformed)?;
    let mut series = Series::new(slug, title, kind);
    series.cover = cover(document);
    series.synopsis = first_text(root, "#series-desc");
    series.status = publication_from_label(labeled_value(root, "Status").as_deref());
    series.site_type = labeled_value(root, "Type").map(|label| label.to_ascii_lowercase());
    series.genres = book_genres(document);
    Ok(series)
}

/// The full-size cover from the page's `og:image`, which the site serves through a resizing proxy.
fn cover(document: &Html) -> Option<String> {
    let meta = document
        .select(&selector(r#"meta[property="og:image"]"#))
        .next()?;
    http::unwrap_cover(attr(meta, "content")?)
}

/// Genres from the `Book` node of the page's JSON-LD graph.
fn book_genres(document: &Html) -> Vec<String> {
    for script in document.select(&selector(JSON_LD)) {
        let raw: String = script.text().collect();
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(nodes) = value.get("@graph").and_then(Value::as_array) else {
            continue;
        };
        let book = nodes
            .iter()
            .find(|node| node.get("@type").and_then(Value::as_str) == Some("Book"));
        if let Some(genres) = book
            .and_then(|node| node.get("genre"))
            .and_then(Value::as_array)
        {
            return genres
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|genre| non_empty(genre.trim().to_owned()))
                .collect();
        }
    }
    Vec::new()
}

/// The series uid and slug the chapter list is requested with.
fn chapter_list_ids(document: &Html) -> Result<(String, String)> {
    let list = document
        .select(&selector("#chapters-list"))
        .next()
        .ok_or_else(malformed)?;
    let uid = attr(list, "data-series-uid")
        .filter(|value| !value.is_empty())
        .ok_or_else(malformed)?;
    let slug = attr(list, "data-series-slug")
        .filter(|value| !value.is_empty())
        .ok_or_else(malformed)?;
    Ok((uid.to_owned(), slug.to_owned()))
}

/// Fetches and parses the chapter list of one series.
fn load_units(uid: &str, slug: &str, kind: MediaKind) -> Result<Units> {
    let show_locked = settings::show_locked()?;
    let path = format!(
        "/?_chapters_html=1&series_uid={}&series_slug={}",
        http::encode(uid),
        http::encode(slug)
    );
    let body: Value = serde_json::from_str(&http::get(&path)?).map_err(|_| malformed())?;
    if body.get("success").and_then(Value::as_bool) != Some(true) {
        return Err(ito_rs::Error::Server(
            "Siren Scans did not return the chapter list".into(),
        ));
    }
    let rows_html = body
        .get("rows_html")
        .and_then(Value::as_str)
        .ok_or_else(malformed)?;
    let site_count = body.get("chapter_count").and_then(Value::as_u64);
    Ok(parse_units(rows_html, kind, show_locked, site_count))
}

/// One `a.chapter-row` of the chapter list.
struct Row {
    uid: String,
    url: String,
    label: String,
    date: Option<f64>,
    locked: bool,
}

/// Builds a series' chapter list from its rows. `site_count` is the total the site reports, when
/// it does.
///
/// Keys are the site's upload ids (`data-ch-uid`), so a locked upload never shares a key with a
/// free one. With `show_locked` off, locked uploads are left out and the catalog is `Partial`.
fn parse_units(
    rows_html: &str,
    kind: MediaKind,
    show_locked: bool,
    site_count: Option<u64>,
) -> Units {
    let fragment = Html::parse_fragment(rows_html);
    let rows: Vec<Row> = fragment
        .select(&selector("a.chapter-row"))
        .filter_map(read_row)
        .collect();

    let mut seen = HashSet::new();
    let mut hidden = false;
    let mut chapters = Vec::new();
    for row in rows {
        if row.locked && !show_locked {
            hidden = true;
            continue;
        }
        if seen.insert(row.uid.clone()) {
            chapters.push(chapter_from_row(row, kind));
        }
    }

    // A repeated row is one upload, so the site's total is compared with the distinct uploads.
    let completeness = if hidden {
        CatalogCompleteness::Partial
    } else if site_count == u64::try_from(chapters.len()).ok() {
        CatalogCompleteness::Complete
    } else {
        CatalogCompleteness::Unknown
    };
    Units {
        chapters,
        catalog: ChapterCatalog {
            scope: CatalogScope::Visible,
            completeness,
        },
    }
}

fn read_row(element: ElementRef<'_>) -> Option<Row> {
    let uid = attr(element, "data-ch-uid").filter(|value| !value.is_empty())?;
    let href = attr(element, "data-ch-url").or_else(|| attr(element, "href"))?;
    Some(Row {
        uid: uid.to_owned(),
        url: http::absolute_url(href)?,
        label: attr(element, "data-ch-label")
            .unwrap_or_default()
            .trim()
            .to_owned(),
        date: attr(element, "data-ch-date")
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|date| date.is_finite() && date.abs() <= 1e11),
        locked: attr(element, "data-ch-locked") == Some("1"),
    })
}

fn chapter_from_row(row: Row, kind: MediaKind) -> Chapter {
    let number = chapter_number(&row.label);
    Chapter {
        title: match number {
            Some(_) => None,
            None => non_empty(row.label),
        },
        chapter: number,
        date_updated: row.date,
        url: Some(row.url),
        paywalled: Some(row.locked),
        ..Chapter::new(row.uid, content_kind(kind))
    }
}

/// The number in a `Chapter 22` label.
fn chapter_number(label: &str) -> Option<f64> {
    let lower = label.trim().to_ascii_lowercase();
    lower
        .strip_prefix("chapter")?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite() && *number >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Publication;

    const SERIES_PAGE: &str = r#"
        <html><head>
          <meta property="og:image" content="https://wsrv.nl/?url=cdn.meowing.org/uploads/66142c16819.avif&amp;w=800">
          <script type="application/ld+json">{"@context":"https://schema.org","@graph":[{"@type":"WebSite","name":"Siren Scans"},{"@type":"Book","name":"A Title","genre":["Fantasy","Romance"]}]}</script>
        </head><body>
          <h1 class="text-3xl">A Title</h1>
          <p id="series-desc" class="line-clamp-3">When a dragon   kidnapped the princess.

…Yeah, right.</p>
          <div><div class="text-xs">Status</div><div class="flex"><span>Ongoing</span></div></div>
          <div><div class="text-xs">Type</div><div class="flex"><span>MANHWA</span></div></div>
          <div id="chapters-list" data-series-uid="66142c0484b" data-series-slug="a-title"></div>
        </body></html>"#;

    fn series_from(page: &str) -> Series {
        let document = Html::parse_document(page);
        parse_series(&document, "a-title".into(), MediaKind::Manga).unwrap()
    }

    #[test]
    fn parses_series_page_metadata() {
        let series = series_from(SERIES_PAGE);
        assert_eq!(series.title, "A Title");
        assert_eq!(
            series.synopsis.as_deref(),
            Some("When a dragon kidnapped the princess. …Yeah, right.")
        );
        assert_eq!(series.status, Publication::Ongoing);
        assert_eq!(series.site_type.as_deref(), Some("manhwa"));
        assert_eq!(series.genres, ["Fantasy", "Romance"]);
        assert_eq!(
            series.cover.as_deref(),
            Some("https://cdn.meowing.org/uploads/66142c16819.avif")
        );
    }

    #[test]
    fn reads_chapter_list_ids() {
        let document = Html::parse_document(SERIES_PAGE);
        let (uid, slug) = chapter_list_ids(&document).unwrap();
        assert_eq!((uid.as_str(), slug.as_str()), ("66142c0484b", "a-title"));
    }

    const ROWS: &str = r#"
        <a href="/a-title-chapter-2" class="chapter-row" data-ch-uid="uid2" data-ch-url="/a-title-chapter-2"
           data-ch-label="Chapter 2" data-ch-locked="1" data-ch-date="1700000000"></a>
        <a href="/a-title-chapter-1" class="chapter-row" data-ch-uid="uid1" data-ch-url="/a-title-chapter-1"
           data-ch-label="Chapter 1" data-ch-locked="0" data-ch-date="1690000000"></a>
        <a href="/a-title-chapter-1" class="chapter-row" data-ch-uid="uid1" data-ch-url="/a-title-chapter-1"
           data-ch-label="Chapter 1" data-ch-locked="0" data-ch-date="1690000000"></a>
        <a href="/a-title-prologue" class="chapter-row" data-ch-uid="uid3" data-ch-url="/a-title-prologue"
           data-ch-label="Prologue" data-ch-locked="0" data-ch-date="1680000000"></a>"#;

    #[test]
    fn hidden_locked_uploads_are_left_out_and_partial() {
        let units = parse_units(ROWS, MediaKind::Manga, false, Some(4));
        let keys: Vec<&str> = units.chapters.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["uid1", "uid3"]);
        assert_eq!(units.chapters[0].chapter, Some(1.0));
        assert_eq!(units.chapters[0].paywalled, Some(false));
        assert_eq!(units.chapters[1].title.as_deref(), Some("Prologue"));
        assert_eq!(units.catalog.completeness, CatalogCompleteness::Partial);
    }

    #[test]
    fn shown_locked_uploads_are_marked_and_keep_their_own_keys() {
        let units = parse_units(ROWS, MediaKind::Manga, true, Some(3));
        let keys: Vec<&str> = units.chapters.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["uid2", "uid1", "uid3"]);
        assert_eq!(units.chapters[0].paywalled, Some(true));
        assert_eq!(units.catalog.completeness, CatalogCompleteness::Complete);
    }

    #[test]
    fn chapter_completeness_is_unknown_without_a_matching_site_total() {
        let units = parse_units(ROWS, MediaKind::Manga, true, None);
        assert_eq!(units.catalog.completeness, CatalogCompleteness::Unknown);
    }

    #[test]
    fn novel_chapters_are_text() {
        let units = parse_units(ROWS, MediaKind::Novel, false, None);
        assert!(
            units
                .chapters
                .iter()
                .all(|c| c.kind == ito_rs::models::ContentKind::Text)
        );
    }

    #[test]
    fn chapter_numbers_parse_labels() {
        assert_eq!(chapter_number("Chapter 22"), Some(22.0));
        assert_eq!(chapter_number("chapter 1.5"), Some(1.5));
        assert_eq!(chapter_number("Prologue"), None);
        assert_eq!(chapter_number("Chapter nan"), None);
    }
}
