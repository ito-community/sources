//! The series model shared by the parsers, and its mapping to Ito entries.

use std::collections::HashSet;

use ito_rs::models::{Chapter, ChapterCatalog, ContentKind, MediaEntry, MediaKind, manga, novel};
use ito_rs::{Error, Result};

use crate::http;

/// Longest series slug accepted from the site.
const MAX_SLUG_CHARS: usize = 200;

/// Publication status as the site labels it, before mapping to a kind's status enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    /// No label, or a label the plugin does not recognise (including upcoming).
    Unknown,
    Ongoing,
    Completed,
    Cancelled,
    Hiatus,
}

impl Publication {
    /// Maps a status label shown by the site. Dropped counts as cancelled.
    pub fn from_label(label: &str) -> Self {
        match label.trim().to_ascii_lowercase().as_str() {
            "ongoing" => Self::Ongoing,
            "completed" => Self::Completed,
            "hiatus" => Self::Hiatus,
            "dropped" | "cancelled" => Self::Cancelled,
            _ => Self::Unknown,
        }
    }

    fn manga(self) -> manga::Status {
        match self {
            Self::Unknown => manga::Status::Unknown,
            Self::Ongoing => manga::Status::Ongoing,
            Self::Completed => manga::Status::Completed,
            Self::Cancelled => manga::Status::Cancelled,
            Self::Hiatus => manga::Status::Hiatus,
        }
    }

    fn novel(self) -> novel::Status {
        match self {
            Self::Unknown => novel::Status::Unknown,
            Self::Ongoing => novel::Status::Ongoing,
            Self::Completed => novel::Status::Completed,
            Self::Cancelled => novel::Status::Cancelled,
            Self::Hiatus => novel::Status::Hiatus,
        }
    }
}

/// A series as read from a card or series page.
#[derive(Debug, Clone)]
pub struct Series {
    /// URL slug, the stable key for the series.
    pub slug: String,
    pub title: String,
    /// Full-size cover on the CDN.
    pub cover: Option<String>,
    pub kind: MediaKind,
    /// Lowercase site type label (`manga`, `manhwa`, `novel`, ...) when the source shows one.
    pub site_type: Option<String>,
    pub synopsis: Option<String>,
    pub authors: Vec<String>,
    pub status: Publication,
    pub genres: Vec<String>,
    /// Latest chapter label and timestamp, when the site supplies them.
    pub latest_chapter: Option<String>,
    pub latest_update: Option<f64>,
    /// Numeric chapter number when the site exposes one.
    pub latest_number: Option<f64>,
    /// Explicit rating printed on the site, when available.
    pub rating: Option<f64>,
}
impl Series {
    /// A series with only its identity. Parsers fill in the fields their source shows.
    pub fn new(slug: String, title: String, kind: MediaKind) -> Self {
        Self {
            slug,
            title,
            cover: None,
            kind,
            site_type: None,
            synopsis: None,
            authors: Vec::new(),
            status: Publication::Unknown,
            genres: Vec::new(),
            latest_chapter: None,
            latest_update: None,
            latest_number: None,
            rating: None,
        }
    }
}

/// A series' chapter list and the catalog state it was read under.
#[derive(Debug, Clone)]
pub struct Units {
    pub chapters: Vec<Chapter>,
    pub catalog: ChapterCatalog,
}

/// Builds the Ito entry for `series`, attaching `units` when they were loaded.
pub fn to_media_entry(series: Series, units: Option<Units>) -> MediaEntry {
    let (chapters, catalog) = match units {
        Some(units) => (Some(units.chapters), Some(units.catalog)),
        None => (None, None),
    };
    let url = Some(series_url(&series.slug));
    let authors = (!series.authors.is_empty()).then_some(series.authors);
    let tags = (!series.genres.is_empty()).then_some(series.genres);
    match series.kind {
        MediaKind::Novel => MediaEntry::Novel(novel::Novel {
            key: series.slug,
            title: series.title,
            authors,
            artist: None,
            description: series.synopsis,
            tags,
            cover: series.cover,
            url,
            status: series.status.novel(),
            content_rating: novel::ContentRating::Suggestive,
            nsfw: 0,
            chapters,
            catalog,
        }),
        _ => MediaEntry::Manga(manga::Manga {
            key: series.slug,
            title: series.title,
            authors,
            artist: None,
            description: series.synopsis,
            tags,
            cover: series.cover,
            url,
            status: series.status.manga(),
            content_rating: manga::ContentRating::Suggestive,
            nsfw: 0,
            viewer: viewer_for(series.site_type.as_deref()),
            chapters,
            catalog,
        }),
    }
}

/// Reading direction for a manga-kind series, from the site's type label.
pub fn viewer_for(site_type: Option<&str>) -> manga::Viewer {
    match site_type.map(str::to_ascii_lowercase).as_deref() {
        Some("manga") => manga::Viewer::Rtl,
        Some("manhwa" | "manhua" | "mangatoon") => manga::Viewer::Webtoon,
        _ => manga::Viewer::Default,
    }
}

/// Ito kind for a site type label. Only `novel` is a novel; every other label is a comic.
pub fn kind_for_type(site_type: &str) -> MediaKind {
    if site_type.eq_ignore_ascii_case("novel") {
        MediaKind::Novel
    } else {
        MediaKind::Manga
    }
}

/// Chapter content kind for a series kind.
pub fn content_kind(kind: MediaKind) -> ContentKind {
    match kind {
        MediaKind::Novel => ContentKind::Text,
        _ => ContentKind::Images,
    }
}

/// Whether `slug` is a single safe URL path segment.
pub fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.chars().count() <= MAX_SLUG_CHARS
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Site path for a series slug.
pub fn series_path(slug: &str) -> String {
    format!("/{slug}")
}

/// Absolute site URL for a series slug.
pub fn series_url(slug: &str) -> String {
    format!("{}{}", http::ORIGIN, series_path(slug))
}

/// Series slug from a site href (`/slug` or the same absolute URL).
pub fn slug_from_href(href: &str) -> Option<String> {
    let url = http::absolute_url(href)?;
    let rest = url.strip_prefix(http::ORIGIN)?.strip_prefix('/')?;
    is_valid_slug(rest).then(|| rest.to_owned())
}

/// Maps a status label-derived publication state onto each kind's status enum.
///
/// Keeps the status mapping in one place for both kinds.
pub fn publication_from_label(label: Option<&str>) -> Publication {
    label.map_or(Publication::Unknown, Publication::from_label)
}

/// Removes repeated series, keeping the first occurrence of each slug.
pub fn dedupe_by_slug(series: Vec<Series>) -> Vec<Series> {
    let mut seen = HashSet::new();
    series
        .into_iter()
        .filter(|item| seen.insert(item.slug.clone()))
        .collect()
}

/// Sets each series' kind from membership in the set of novel slugs.
pub fn with_kinds(series: Vec<Series>, novels: &HashSet<String>) -> Vec<Series> {
    series
        .into_iter()
        .map(|mut item| {
            item.kind = if novels.contains(&item.slug) {
                MediaKind::Novel
            } else {
                MediaKind::Manga
            };
            item
        })
        .collect()
}

/// Key and kind of an entry the plugin can update. Anime entries are not offered by this source.
pub fn entry_identity(entry: &MediaEntry) -> Result<(&str, MediaKind)> {
    match entry {
        MediaEntry::Manga(manga) => Ok((&manga.key, MediaKind::Manga)),
        MediaEntry::Novel(novel) => Ok((&novel.key, MediaKind::Novel)),
        MediaEntry::Anime(_) => Err(Error::Unsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_single_safe_segments() {
        assert!(is_valid_slug("nano-machine"));
        assert!(is_valid_slug("series_01"));
        assert!(!is_valid_slug(""));
        assert!(!is_valid_slug("a/b"));
        assert!(!is_valid_slug("a?b=1"));
        assert!(!is_valid_slug("a..b"));
        assert!(!is_valid_slug("a b"));
        assert!(!is_valid_slug(&"a".repeat(201)));
    }

    #[test]
    fn slug_from_href_accepts_site_paths_only() {
        assert_eq!(
            slug_from_href("/nano-machine").as_deref(),
            Some("nano-machine")
        );
        assert_eq!(
            slug_from_href("https://sirenscans.net/nano-machine").as_deref(),
            Some("nano-machine")
        );
        assert_eq!(slug_from_href("/"), None);
        assert_eq!(slug_from_href("https://example.test/nano"), None);
        assert_eq!(slug_from_href("//sirenscans.net/nano"), None);
        assert_eq!(slug_from_href("/?browse"), None);
    }

    #[test]
    fn site_types_map_to_kinds_and_viewers() {
        assert_eq!(kind_for_type("novel"), MediaKind::Novel);
        assert_eq!(kind_for_type("NOVEL"), MediaKind::Novel);
        assert_eq!(kind_for_type("manhwa"), MediaKind::Manga);
        assert!(matches!(viewer_for(Some("MANGA")), manga::Viewer::Rtl));
        assert!(matches!(viewer_for(Some("manhwa")), manga::Viewer::Webtoon));
        assert!(matches!(
            viewer_for(Some("mangatoon")),
            manga::Viewer::Webtoon
        ));
        assert!(matches!(viewer_for(None), manga::Viewer::Default));
    }

    #[test]
    fn status_labels_map_conservatively() {
        assert_eq!(Publication::from_label("Ongoing"), Publication::Ongoing);
        assert_eq!(
            Publication::from_label(" Completed "),
            Publication::Completed
        );
        assert_eq!(Publication::from_label("Dropped"), Publication::Cancelled);
        assert_eq!(Publication::from_label("Upcoming"), Publication::Unknown);
        assert_eq!(publication_from_label(None), Publication::Unknown);
    }

    #[test]
    fn dedupe_keeps_first_slug() {
        let first = Series::new("a".into(), "First".into(), MediaKind::Manga);
        let second = Series::new("a".into(), "Second".into(), MediaKind::Manga);
        let kept = dedupe_by_slug(vec![first, second]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].title, "First");
    }

    #[test]
    fn novel_entries_get_text_chapters_and_no_viewer() {
        let mut series = Series::new("tale".into(), "Tale".into(), MediaKind::Novel);
        series.authors = vec!["A".into()];
        let entry = to_media_entry(series, None);
        let MediaEntry::Novel(novel) = entry else {
            panic!("expected a novel entry");
        };
        assert_eq!(novel.key, "tale");
        assert_eq!(novel.url.as_deref(), Some("https://sirenscans.net/tale"));
        assert!(novel.chapters.is_none());
        assert_eq!(novel.authors, Some(vec!["A".to_owned()]));
    }
}
