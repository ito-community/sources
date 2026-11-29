//! Search, browse, listing, and suggestion requests.

use std::collections::HashSet;

use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SearchCapabilities,
    SearchSuggestion,
};
use ito_rs::models::{FilterItem, MediaEntry, MediaKind, MediaPageResult};
use ito_rs::{Error, Result};
use serde_json::Value;

use crate::cards;
use crate::entry::{self, Series};
use crate::http;
use crate::tags::TAGS;
use crate::util::malformed;

/// Listing id for the weekly trending section on the home page.
pub const TRENDING_ID: &str = "trending";
/// Prefix for a home genre tile listing.
pub fn genre_listing_id(tag: &str) -> String {
    format!("genre:{}", http::encode(tag))
}

/// Page of the weekly trending slide cards.
const TRENDING_PATH: &str = "/?_trending=1&range=weekly";
/// Results per search page, as the site returns them.
const PAGE_SIZE: i64 = 20;
/// Upper bound on pages read when listing every novel. Covers far more than the site lists today.
const MAX_NOVEL_PAGES: i64 = 50;
/// Sort value that sends no sort parameter, which is the site's default order.
const DEFAULT_SORT: &str = "latest";

const TYPE_CONTROL: &str = "type";
const STATUS_CONTROL: &str = "status";
const SORT_CONTROL: &str = "sort";
const TAG_CONTROL: &str = "tag";

/// Sort choices as `(value sent to the site, label)`.
const SORTS: &[(&str, &str)] = &[
    (DEFAULT_SORT, "Latest"),
    ("trending", "Trending"),
    ("popular", "Popular"),
    ("views", "Views"),
    ("rating", "Rating"),
    ("az", "A to Z"),
    ("za", "Z to A"),
];

/// Site type labels as `(value sent to the site, label)`.
const TYPES: &[(&str, &str)] = &[
    ("manga", "Manga"),
    ("mangatoon", "Mangatoon"),
    ("manhua", "Manhua"),
    ("manhwa", "Manhwa"),
    ("novel", "Novel"),
];

/// Publication states the site filters by, as `(value sent to the site, label)`.
const STATUSES: &[(&str, &str)] = &[("ongoing", "Ongoing"), ("completed", "Completed")];

/// Search and browse controls, plus the flags telling the host which requests they apply to.
pub fn capabilities() -> SearchCapabilities {
    let filters = ControlSection::new("filters", "Filters")
        .control(select_control(TYPE_CONTROL, "Type", TYPES, None))
        .control(select_control(STATUS_CONTROL, "Status", STATUSES, None))
        .control(
            Control::multi_select(
                TAG_CONTROL,
                "Tags",
                OptionSource::inline(
                    TAGS.iter()
                        .map(|tag| ChoiceOption::new(*tag, *tag))
                        .collect(),
                ),
                Vec::new(),
            )
            .summary("Series must have every selected tag."),
        );
    let sort = select_control(SORT_CONTROL, "Sort", SORTS, Some(DEFAULT_SORT));
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE
            | SearchCapabilities::SUGGESTIONS
            | SearchCapabilities::FILTERS_WITH_QUERY,
        sort: Some(sort),
        sections: vec![filters],
    }
}

fn select_control(
    id: &str,
    title: &str,
    choices: &[(&str, &str)],
    default: Option<&str>,
) -> Control {
    let options = choices
        .iter()
        .map(|(value, label)| ChoiceOption::new(*value, *label))
        .collect();
    Control::select(
        id,
        title,
        OptionSource::inline(options),
        default.map(str::to_owned),
    )
}

/// Filter values read from the host's control values.
#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    site_type: Option<String>,
    status: Option<String>,
    /// Sort sent with the request. `None` means the site's default order.
    sort: Option<String>,
    tags: Vec<String>,
}

fn options_from(values: &ControlValues) -> Result<Options> {
    Ok(Options {
        site_type: values.select(TYPE_CONTROL)?.map(str::to_owned),
        status: values.select(STATUS_CONTROL)?.map(str::to_owned),
        sort: values
            .select(SORT_CONTROL)?
            .filter(|sort| *sort != DEFAULT_SORT)
            .map(str::to_owned),
        tags: values.multi_select(TAG_CONTROL)?.to_vec(),
    })
}

/// Search results for `query` on `page`, restricted to `kind` when it is given.
pub fn search(
    query: &str,
    page: i32,
    kind: Option<MediaKind>,
    filters: &[FilterItem],
) -> Result<MediaPageResult> {
    let values = ControlValues::search(&capabilities(), filters)?;
    let mut options = options_from(&values)?;
    match kind {
        None => {}
        Some(MediaKind::Novel) => match options.site_type.as_deref() {
            None => options.site_type = Some("novel".to_owned()),
            Some("novel") => {}
            // The chosen comic type cannot match a novel-only request.
            Some(_) => return Ok(empty_page()),
        },
        Some(MediaKind::Manga) => {
            if options.site_type.as_deref() == Some("novel") {
                return Ok(empty_page());
            }
        }
        Some(MediaKind::Anime) => return Err(Error::Unsupported),
    }
    let fetched = fetch(&search_path(query, page, &options))?;
    Ok(into_page(fetched.series, fetched.has_more, kind))
}

/// Series for a home or browse listing, preserving catalog pagination.
pub fn listing(id: &str, page: i32) -> Result<MediaPageResult> {
    if id == TRENDING_ID {
        if page > 1 {
            return Ok(empty_page());
        }
        return Ok(MediaPageResult {
            entries: trending(&novel_slugs()?)?,
            has_next_page: false,
        });
    }
    if let Some(tag) = id.strip_prefix("genre:") {
        let tag = decode_tag(tag)
            .ok_or_else(|| Error::NotFound(format!("unknown Siren Scans listing {id}")))?;
        if !TAGS.contains(&tag.as_str()) {
            return Err(Error::NotFound(format!("unknown Siren Scans listing {id}")));
        }
        let options = Options {
            tags: vec![tag],
            ..Options::default()
        };
        let fetched = fetch(&search_path("", page, &options))?;
        return Ok(into_page(fetched.series, fetched.has_more, None));
    }
    if !SORTS.iter().any(|(value, _)| *value == id) {
        return Err(Error::NotFound(format!("unknown Siren Scans listing {id}")));
    }
    let options = Options {
        sort: (id != DEFAULT_SORT).then(|| id.to_owned()),
        ..Options::default()
    };
    let fetched = fetch(&search_path("", page, &options))?;
    Ok(into_page(fetched.series, fetched.has_more, None))
}

fn decode_tag(value: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else if bytes[index] == b'+' {
            decoded.push(b' ');
            index += 1;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Trending series from the weekly slide cards, typed against `novels`.
pub fn trending(novels: &HashSet<String>) -> Result<Vec<MediaEntry>> {
    let html = http::get(TRENDING_PATH)?;
    let series = entry::with_kinds(cards::slide_cards(&html), novels);
    Ok(series
        .into_iter()
        .map(|series| entry::to_media_entry(series, None))
        .collect())
}

/// Title suggestions for a partial query. Queries under two characters get none.
pub fn suggestions(query: &str, kind: Option<MediaKind>) -> Result<Vec<SearchSuggestion>> {
    let term = query.trim();
    if term.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let body = http::get(&format!("/?_ajax=suggest&q={}", http::encode(term)))?;
    parse_suggestions(&body, kind)
}

fn parse_suggestions(body: &str, kind: Option<MediaKind>) -> Result<Vec<SearchSuggestion>> {
    let value: Value = serde_json::from_str(body).map_err(|_| malformed())?;
    if value.get("success").and_then(Value::as_bool) != Some(true) {
        return Err(Error::Server(
            "Siren Scans returned an unsuccessful suggestion response".to_owned(),
        ));
    }
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(malformed)?;
    let mut out = Vec::new();
    for item in items {
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .ok_or_else(malformed)?;
        let site_type = item
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(malformed)?;
        if kind.is_some_and(|kind| entry::kind_for_type(site_type) != kind) {
            continue;
        }
        out.push(SearchSuggestion {
            query: title.to_owned(),
            subtitle: None,
        });
    }
    Ok(out)
}

/// Slugs of every novel the site lists, read by paging the novel-type search.
pub fn novel_slugs() -> Result<HashSet<String>> {
    let mut slugs = HashSet::new();
    for page in 0..MAX_NOVEL_PAGES {
        let fetched = fetch(&format!(
            "/?_ajax=search&type=novel&offset={}",
            page * PAGE_SIZE
        ))?;
        slugs.extend(fetched.series.into_iter().map(|series| series.slug));
        if !fetched.has_more {
            return Ok(slugs);
        }
    }
    Err(Error::Server(
        "Siren Scans lists more novels than the plugin reads".to_owned(),
    ))
}

struct SearchPage {
    series: Vec<Series>,
    has_more: bool,
}

fn fetch(path: &str) -> Result<SearchPage> {
    parse_search_json(&http::get(path)?)
}

fn parse_search_json(body: &str) -> Result<SearchPage> {
    let value: Value = serde_json::from_str(body).map_err(|_| malformed())?;
    let html = value
        .get("html")
        .and_then(Value::as_str)
        .ok_or_else(malformed)?;
    let has_more = value
        .get("has_more")
        .and_then(Value::as_bool)
        .ok_or_else(malformed)?;
    Ok(SearchPage {
        series: entry::dedupe_by_slug(cards::search_cards(html)),
        has_more,
    })
}

fn into_page(series: Vec<Series>, has_more: bool, kind: Option<MediaKind>) -> MediaPageResult {
    let entries = series
        .into_iter()
        .filter(|series| kind.is_none_or(|kind| series.kind == kind))
        .map(|series| entry::to_media_entry(series, None))
        .collect();
    MediaPageResult {
        entries,
        has_next_page: has_more,
    }
}

fn empty_page() -> MediaPageResult {
    MediaPageResult {
        entries: Vec::new(),
        has_next_page: false,
    }
}

/// Zero-based search offset for a one-based page. Nonpositive pages read the first page.
fn offset(page: i32) -> i64 {
    (i64::from(page).max(1) - 1) * PAGE_SIZE
}

/// Search request path. The sort is dropped when a query is present, because the site ignores it then.
fn search_path(term: &str, page: i32, options: &Options) -> String {
    let mut query = format!("_ajax=search&offset={}", offset(page));
    let term = term.trim();
    if !term.is_empty() {
        query.push_str("&q=");
        query.push_str(&http::encode(term));
    }
    if let Some(site_type) = &options.site_type {
        query.push_str("&type=");
        query.push_str(&http::encode(site_type));
    }
    if let Some(status) = &options.status {
        query.push_str("&status=");
        query.push_str(&http::encode(status));
    }
    if term.is_empty()
        && let Some(sort) = &options.sort
    {
        query.push_str("&sort=");
        query.push_str(&http::encode(sort));
    }
    for tag in &options.tags {
        query.push_str("&tag[]=");
        query.push_str(&http::encode(tag));
    }
    format!("/?{query}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_one_based_and_clamped() {
        assert_eq!(offset(0), 0);
        assert_eq!(offset(1), 0);
        assert_eq!(offset(2), 20);
        assert_eq!(offset(3), 40);
        assert_eq!(offset(-4), 0);
    }

    #[test]
    fn search_path_omits_default_sort_and_sort_with_query() {
        let plain = Options::default();
        assert_eq!(search_path("", 1, &plain), "/?_ajax=search&offset=0");
        assert_eq!(
            search_path(
                "king",
                2,
                &Options {
                    sort: Some("popular".into()),
                    ..Options::default()
                }
            ),
            "/?_ajax=search&offset=20&q=king"
        );
        assert_eq!(
            search_path(
                "",
                1,
                &Options {
                    sort: Some("popular".into()),
                    ..Options::default()
                }
            ),
            "/?_ajax=search&offset=0&sort=popular"
        );
    }

    #[test]
    fn search_path_repeats_tags_and_encodes_values() {
        let options = Options {
            site_type: Some("manhwa".into()),
            status: Some("completed".into()),
            sort: None,
            tags: vec!["mature".into(), "slice-of-life".into()],
        };
        assert_eq!(
            search_path("a b", 1, &options),
            "/?_ajax=search&offset=0&q=a%20b&type=manhwa&status=completed&tag[]=mature&tag[]=slice-of-life"
        );
    }

    #[test]
    fn tag_values_are_sent_verbatim() {
        let options = Options {
            tags: vec!["slice of life".into()],
            ..Options::default()
        };
        assert_eq!(
            search_path("", 1, &options),
            "/?_ajax=search&offset=0&tag[]=slice%20of%20life"
        );
    }
    #[test]

    fn genre_tile_listing_ids_round_trip_to_exact_paged_tag_queries() {
        let id = genre_listing_id("slice of life");
        assert_eq!(id, "genre:slice%20of%20life");
        let tag = decode_tag(id.strip_prefix("genre:").expect("namespaced genre id"))
            .expect("encoded genre label");
        assert_eq!(tag, "slice of life");
        assert!(TAGS.contains(&tag.as_str()));
        assert_eq!(
            search_path(
                "",
                3,
                &Options {
                    tags: vec![tag],
                    ..Options::default()
                }
            ),
            "/?_ajax=search&offset=40&tag[]=slice%20of%20life"
        );
    }

    #[test]
    fn search_json_requires_html_and_has_more() {
        let page = parse_search_json(
            r#"{"html":"<a href=\"/one\" data-type=\"novel\"><h2>One</h2></a>","has_more":true}"#,
        )
        .expect("well-formed search page");
        assert_eq!(page.series.len(), 1);
        assert!(page.has_more);
        assert!(parse_search_json(r#"{"html":""}"#).is_err());
        assert!(parse_search_json("not json").is_err());
    }

    #[test]
    fn suggestions_require_success_and_filter_by_kind() {
        let body = r#"{"success":true,"items":[
            {"title":" Nano Machine ","type":"manhwa"},
            {"title":"Tale","type":"novel"}]}"#;
        let all = parse_suggestions(body, None).expect("suggestions");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].query, "Nano Machine");
        let novels = parse_suggestions(body, Some(MediaKind::Novel)).expect("suggestions");
        assert_eq!(novels.len(), 1);
        assert_eq!(novels[0].query, "Tale");
        assert!(parse_suggestions(r#"{"success":false,"items":[]}"#, None).is_err());
    }
}
