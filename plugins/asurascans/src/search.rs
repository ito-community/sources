//! Browse, filtered search and autocomplete use the public API called by BrowseFilters and SearchBar.
use crate::{helpers, series};
use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SearchCapabilities,
    SearchSuggestion,
};
use ito_rs::models::{FilterItem, Listing, manga::PageResult};
use ito_rs::{Error, Result};
use std::collections::HashSet;

/// Slugs, not numeric IDs: the API accepts a comma-separated intersection of genre slugs.
pub const GENRES: &[(&str, &str)] = &[
    ("action", "Action"),
    ("adventure", "Adventure"),
    ("comedy", "Comedy"),
    ("crazy-mc", "Crazy MC"),
    ("dark-fantasy", "Dark Fantasy"),
    ("demon", "Demon"),
    ("drama", "Drama"),
    ("dungeons", "Dungeons"),
    ("fantasy", "Fantasy"),
    ("game", "Game"),
    ("genius-mc", "Genius MC"),
    ("isekai", "Isekai"),
    ("magic", "Magic"),
    ("martial-arts", "Martial Arts"),
    ("murim", "Murim"),
    ("mystery", "Mystery"),
    ("necromancer", "Necromancer"),
    ("overpowered", "Overpowered"),
    ("psychological", "Psychological"),
    ("regression", "Regression"),
    ("reincarnation", "Reincarnation"),
    ("revenge", "Revenge"),
    ("romance", "Romance"),
    ("school-life", "School Life"),
    ("sci-fi", "Sci-fi"),
    ("shoujo", "Shoujo"),
    ("shounen", "Shounen"),
    ("slice-of-life", "Slice of Life"),
    ("supernatural", "Supernatural"),
    ("system", "System"),
    ("tower", "Tower"),
    ("tragedy", "Tragedy"),
    ("transmigration", "Transmigration"),
    ("villain", "Villain"),
    ("violence", "Violence"),
    ("wuxia", "Wuxia"),
];
const SORTS: &[(&str, &str)] = &[
    ("latest", "Latest update"),
    ("popular", "Popular"),
    ("rating", "Rating"),
    ("az", "A–Z"),
    ("za", "Z–A"),
    ("newest", "Newest"),
];
const TYPES: &[(&str, &str)] = &[
    ("manhwa", "Manhwa"),
    ("manhua", "Manhua"),
    ("manga", "Mangatoon"),
];
const STATUSES: &[(&str, &str)] = &[
    ("ongoing", "Ongoing"),
    ("completed", "Completed"),
    ("hiatus", "Hiatus"),
    ("dropped", "Dropped"),
    ("axed", "Axed"),
];
const PAGE_SIZE: i64 = 20;

fn choices(options: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        options
            .iter()
            .map(|(value, label)| ChoiceOption::new(*value, *label))
            .collect(),
    )
}

pub fn capabilities() -> SearchCapabilities {
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE
            | SearchCapabilities::SORT_WITH_QUERY
            | SearchCapabilities::FILTERS_WITH_QUERY
            | SearchCapabilities::SUGGESTIONS,
        sort: Some(Control::select(
            "sort",
            "Sort",
            choices(SORTS),
            Some("latest".into()),
        )),
        sections: vec![
            ControlSection::new("filters", "Filters")
                .control(Control::select("type", "Type", choices(TYPES), None))
                .control(Control::select("status", "Status", choices(STATUSES), None))
                .control(
                    Control::multi_select("genres", "Genres", choices(GENRES), Vec::new())
                        .summary("Series must have every selected genre."),
                )
                .control(Control::integer(
                    "min_chapters",
                    "Minimum chapters",
                    1,
                    20_000,
                ))
                .control(Control::text("author", "Author", ""))
                .control(Control::text("artist", "Artist", "")),
        ],
    }
}

#[derive(Debug, Default)]
struct Options {
    sort: Option<String>,
    format: Option<String>,
    status: Option<String>,
    genres: Vec<String>,
    min_chapters: Option<i64>,
    author: String,
    artist: String,
}

pub fn search(query: &str, page: i32, filters: &[FilterItem]) -> Result<PageResult> {
    let values = ControlValues::search(&capabilities(), filters)?;
    let options = Options {
        sort: values.select("sort")?.map(str::to_owned),
        format: values.select("type")?.map(str::to_owned),
        status: values.select("status")?.map(str::to_owned),
        genres: values.multi_select("genres")?.to_vec(),
        min_chapters: values.integer("min_chapters")?,
        author: values.text("author")?.trim().to_owned(),
        artist: values.text("artist")?.trim().to_owned(),
    };
    series::page(&helpers::api_get(&path(query, page, &options))?)
}

pub fn listing(id: &str, page: i32) -> Result<PageResult> {
    let mut options = Options::default();
    match id {
        "browse" | "latest" => {}
        "popular" => options.sort = Some("popular".into()),
        _ => {
            let slug = id
                .strip_prefix("genre:")
                .filter(|slug| GENRES.iter().any(|(known, _)| known == slug))
                .ok_or_else(|| Error::NotFound("Unknown Asura Scans listing".into()))?;
            options.genres.push(slug.into());
        }
    }
    series::page(&helpers::api_get(&path("", page, &options))?)
}

pub fn target(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}

fn path(query: &str, page: i32, options: &Options) -> String {
    let offset = (i64::from(page).max(1) - 1) * PAGE_SIZE;
    let (sort, order) = match options.sort.as_deref() {
        Some("az") => ("title", "asc"),
        Some("za") => ("title", "desc"),
        Some("popular") => ("popular", "desc"),
        Some("rating") => ("rating", "desc"),
        Some("newest") => ("newest", "desc"),
        _ => ("latest", "desc"),
    };
    let mut url = format!("/series?sort={sort}&order={order}&limit={PAGE_SIZE}&offset={offset}");
    for (key, value) in [
        ("search", query.trim()),
        ("type", options.format.as_deref().unwrap_or_default()),
        ("status", options.status.as_deref().unwrap_or_default()),
        ("author", &options.author),
        ("artist", &options.artist),
    ] {
        if !value.is_empty() {
            url.push_str(&format!("&{key}={}", encode(value)));
        }
    }
    if !options.genres.is_empty() {
        url.push_str(&format!("&genres={}", encode(&options.genres.join(","))));
    }
    if let Some(min) = options.min_chapters {
        url.push_str(&format!("&min_chapters={min}"));
    }
    url
}

pub fn suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
    let query = query.trim();
    if query.chars().count() < 2 {
        return Ok(Vec::new());
    }
    parse_suggestions(&helpers::api_get(&format!("/search?q={}", encode(query)))?)
}

fn parse_suggestions(body: &[u8]) -> Result<Vec<SearchSuggestion>> {
    let page = series::page(body)?;
    let mut seen = HashSet::new();
    Ok(page
        .entries
        .into_iter()
        .filter(|manga| {
            !manga.title.is_empty() && manga.title.len() <= 256 && seen.insert(manga.title.clone())
        })
        .take(8)
        .map(|manga| SearchSuggestion {
            query: manga.title,
            subtitle: None,
        })
        .collect())
}

pub fn encode(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::controls::{validate_capabilities, validate_suggestions};
    use ito_rs::models::FilterValue;

    #[test]
    fn controls_validate_and_genre_values_match_the_live_catalog() {
        validate_capabilities(&capabilities()).expect("capabilities validate");
        let data: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/genres.json")).expect("genres JSON");
        let observed: Vec<_> = data["data"]
            .as_array()
            .expect("genres")
            .iter()
            .map(|g| {
                (
                    g["slug"].as_str().expect("slug"),
                    g["name"].as_str().expect("name"),
                )
            })
            .collect();
        assert_eq!(GENRES, observed);
    }

    #[test]
    fn query_sort_and_filters_combine_and_every_value_is_encoded() {
        let options = Options {
            sort: Some("az".into()),
            format: Some("manhwa".into()),
            status: Some("ongoing".into()),
            genres: vec!["action".into(), "romance".into()],
            min_chapters: Some(150),
            author: "A & B".into(),
            artist: "Studio / X".into(),
        };
        let url = path("  Solo Leveling? 한국  ", 3, &options);
        assert_eq!(
            url,
            "/series?sort=title&order=asc&limit=20&offset=40&search=Solo%20Leveling%3F%20%ED%95%9C%EA%B5%AD&type=manhwa&status=ongoing&author=A%20%26%20B&artist=Studio%20%2F%20X&genres=action%2Cromance&min_chapters=150"
        );
        assert!(path("", -1, &Options::default()).ends_with("offset=0"));
        assert!(
            path(
                "",
                1,
                &Options {
                    sort: Some("za".into()),
                    ..Options::default()
                }
            )
            .contains("sort=title&order=desc")
        );
    }

    #[test]
    fn canonical_filters_reach_the_request_builder() {
        let filters = vec![FilterItem {
            type_name: "select".into(),
            name: "sort".into(),
            value: FilterValue::String("rating".into()),
        }];
        let cap = capabilities();
        let values = ControlValues::search(&cap, &filters).expect("canonical filters");
        assert_eq!(values.select("sort").expect("sort"), Some("rating"));
        assert_eq!(values.integer("min_chapters").expect("optional min"), None);
    }

    #[test]
    fn observed_autocomplete_is_titles_not_another_search_request() {
        let suggestions = parse_suggestions(include_bytes!("fixtures/search_suggestions.json"))
            .expect("suggestions");
        assert_eq!(suggestions.len(), 4);
        assert_eq!(suggestions[0].query, "30 Years Since the Prologue");
        validate_suggestions(&suggestions).expect("valid suggestions");
        assert_eq!(encode("a+b&c"), "a%2Bb%26c");
    }
}
