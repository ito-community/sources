//! Parsers for the HTML cards used by search, browse, and home sections.

use ito_rs::models::MediaKind;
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
    series.synopsis = first_text(link, "p");
    series.genres = link
        .select(&selector("div.mt-2 span"))
        .map(text)
        .filter(|genre| !genre.is_empty())
        .collect();
    Some(series)
}

/// Series in the recently updated list, one per series. Kinds are assigned later by the caller.
pub fn recent_series(fragment: &str) -> Vec<Series> {
    let root = Html::parse_fragment(fragment);
    let series = root
        .select(&selector("a[data-series-slug]"))
        .filter_map(recent_row)
        .collect();
    entry::dedupe_by_slug(series)
}

fn recent_row(row: ElementRef<'_>) -> Option<Series> {
    let slug = attr(row, "data-series-slug")
        .map(str::trim)
        .filter(|slug| entry::is_valid_slug(slug))?
        .to_owned();
    let title =
        attr(row, "data-series-title").and_then(|title| non_empty(title.trim().to_owned()))?;
    let mut series = Series::new(slug, title, MediaKind::Manga);
    series.cover = attr(row, "data-ch-cover").and_then(http::unwrap_cover);
    Some(series)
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
              <a href="/featured-one" data-slide-card><h3>Featured One</h3><p>Synopsis.</p>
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
    fn recent_rows_dedupe_by_series_slug() {
        let html = r#"
            <a href="/chapter-1" data-series-slug="one" data-series-title="One" data-ch-cover="https://wsrv.nl/?url=cdn.meowing.org/uploads/c1.avif"></a>
            <a href="/chapter-2" data-series-slug="one" data-series-title="One"></a>
            <a href="/chapter-3" data-series-slug="bad/slug" data-series-title="Bad"></a>
        "#;
        let series = recent_series(html);
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].slug, "one");
        assert_eq!(
            series[0].cover.as_deref(),
            Some("https://cdn.meowing.org/uploads/c1.avif")
        );
    }
}
