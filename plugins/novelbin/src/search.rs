//! Search looks through the site's whole-catalog index; browsing, without a search term, reads one
//! of its status or genre lists. The site cannot combine a list with a search term, so the
//! capabilities offer the list picker for browsing only.

use crate::{
    array, get_list, has_catalog_slug, host_error, index_page, listing_path, page_result,
    require_usable_rows, string,
};
use ito_rs::Result;
use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SearchCapabilities,
};
use ito_rs::models::{FilterItem, Listing, MediaPageResult};
use serde_json::Value;

/// The genres of the site's genre index, by the slug its list files use.
const GENRES: &[(&str, &str)] = &[
    ("action", "Action"),
    ("adventure", "Adventure"),
    ("comedy", "Comedy"),
    ("drama", "Drama"),
    ("eastern", "Eastern"),
    ("fan-fiction", "Fan Fiction"),
    ("fantasy", "Fantasy"),
    ("game", "Game"),
    ("harem", "Harem"),
    ("historical", "Historical"),
    ("horror", "Horror"),
    ("isekai", "Isekai"),
    ("josei", "Josei"),
    ("litrpg", "Litrpg"),
    ("magic", "Magic"),
    ("magical-realism", "Magical Realism"),
    ("martial-arts", "Martial Arts"),
    ("mature", "Mature"),
    ("mecha", "Mecha"),
    ("military", "Military"),
    ("modern-life", "Modern Life"),
    ("mystery", "Mystery"),
    ("other", "Other"),
    ("psychological", "Psychological"),
    ("reincarnation", "Reincarnation"),
    ("romance", "Romance"),
    ("school-life", "School Life"),
    ("sci-fi", "Sci Fi"),
    ("seinen", "Seinen"),
    ("shoujo", "Shoujo"),
    ("shoujo-ai", "Shoujo Ai"),
    ("shounen", "Shounen"),
    ("shounen-ai", "Shounen Ai"),
    ("slice-of-life", "Slice Of Life"),
    ("sports", "Sports"),
    ("supernatural", "Supernatural"),
    ("system", "System"),
    ("thriller", "Thriller"),
    ("tragedy", "Tragedy"),
    ("urban", "Urban"),
    ("war", "War"),
    ("wuxia", "Wuxia"),
    ("xianxia", "Xianxia"),
    ("xuanhuan", "Xuanhuan"),
    ("yaoi", "Yaoi"),
    ("yuri", "Yuri"),
];
const STATUSES: &[(&str, &str)] = &[("ongoing", "Ongoing"), ("completed", "Completed")];
const LIST: &str = "list";

pub fn capabilities() -> SearchCapabilities {
    let options = STATUSES
        .iter()
        .map(|(slug, name)| ChoiceOption::new(format!("status:{slug}"), *name).grouped("Status"))
        .chain(
            GENRES.iter().map(|(slug, name)| {
                ChoiceOption::new(format!("genre:{slug}"), *name).grouped("Genre")
            }),
        )
        .chain([
            ChoiceOption::new("popular", "Popular novels").grouped("Collections"),
            ChoiceOption::new("genre:hot", "Hot novels").grouped("Collections"),
        ])
        .collect();
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE,
        sort: None,
        sections: vec![ControlSection::new("browse", "Browse").control(
            Control::select(LIST, "List", OptionSource::inline(options), None).summary(
                "Lists a status or a genre when the search box is empty. \
                 Without one, the latest updates are listed.",
            ),
        )],
    }
}

pub fn search(query: &str, page: i32, filters: &[FilterItem]) -> Result<MediaPageResult> {
    let query = query.trim();
    if !query.is_empty() {
        return search_page(&get_list("lists/web_search.json")?, query, page);
    }
    let values = ControlValues::search(&capabilities(), filters)?;
    let (path, paging) = listing_path(&browse_listing(values.select(LIST)?), page)?;
    page_result(&get_list(&path)?, page, paging)
}

fn browse_listing(selected: Option<&str>) -> Listing {
    let id = selected.unwrap_or("latest");
    crate::home::listing(id, id)
}

/// Rows whose title, alternative titles or slug match every word of `query`, best match first:
/// the exact title, a title that starts with the query, a title that contains it, a title with
/// all of its words, an alternative title that contains it, then any other match. The index order
/// settles ties.
pub fn search_page(data: &Value, query: &str, page: i32) -> Result<MediaPageResult> {
    let items = array(data).ok_or_else(host_error)?;
    require_usable_rows(items)?;
    let phrase = query.trim().to_lowercase();
    let words: Vec<&str> = phrase.split_whitespace().collect();
    let mut matches: Vec<(u8, &Value)> = items
        .iter()
        .filter(|item| has_catalog_slug(item))
        .filter_map(|item| Some((rank(item, &phrase, &words)?, item)))
        .collect();
    matches.sort_by_key(|(rank, _)| *rank);
    index_page(matches.into_iter().map(|(_, item)| item), page)
}

fn rank(item: &Value, phrase: &str, words: &[&str]) -> Option<u8> {
    let title = string(item, "title").unwrap_or_default().to_lowercase();
    if title == phrase {
        return Some(0);
    }
    if title.starts_with(phrase) {
        return Some(1);
    }
    if title.contains(phrase) {
        return Some(2);
    }
    if words.iter().all(|word| title.contains(word)) {
        return Some(3);
    }
    let alternatives = string(item, "alternative_titles")
        .unwrap_or_default()
        .to_lowercase();
    if alternatives.contains(phrase) {
        return Some(4);
    }
    let slug = string(item, "slug").unwrap_or_default().to_lowercase();
    words
        .iter()
        .all(|word| title.contains(word) || alternatives.contains(word) || slug.contains(word))
        .then_some(5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PAGE_SIZE;
    use ito_rs::controls::validate_capabilities;
    use ito_rs::models::{FilterValue, MediaEntry};
    use serde_json::json;

    fn keys(page: &MediaPageResult) -> Vec<&str> {
        page.entries.iter().map(MediaEntry::key).collect()
    }

    fn selected(value: &str) -> Vec<FilterItem> {
        vec![FilterItem {
            type_name: "select".into(),
            name: LIST.into(),
            value: FilterValue::String(value.into()),
        }]
    }

    #[test]
    fn the_capabilities_pass_the_sdk_validator_and_offer_every_list_once() {
        let capabilities = capabilities();
        validate_capabilities(&capabilities).expect("capabilities are valid");
        assert_eq!(capabilities.flags, SearchCapabilities::BROWSE);
        let control = &capabilities.sections[0].controls[0];
        let ito_rs::controls::ControlKind::Select(select) = &control.kind else {
            panic!("expected a select control");
        };
        let OptionSource::Inline(options) = &select.options else {
            panic!("expected inline options");
        };
        let values: std::collections::HashSet<_> = options.iter().map(|o| &o.value).collect();
        assert_eq!(values.len(), options.len());
        assert!(values.contains(&"status:completed".to_owned()));
        assert!(values.contains(&"genre:sci-fi".to_owned()));
    }

    #[test]
    fn browsing_reads_the_selected_list_and_otherwise_the_latest_updates() {
        let capabilities = capabilities();
        let id = |filters: &[FilterItem]| {
            let values = ControlValues::search(&capabilities, filters).expect("valid filters");
            let listing = browse_listing(values.select(LIST).expect("select value"));
            listing_path(&listing, 2).expect("known list").0
        };
        assert_eq!(id(&[]), "lists/web_latest_2.json");
        assert_eq!(
            id(&selected("status:completed")),
            "lists/web_status_completed_2.json"
        );
        assert_eq!(
            id(&selected("genre:martial-arts")),
            "lists/web_genre_martial-arts_2.json"
        );
    }

    #[test]
    fn a_list_that_is_not_a_catalog_segment_is_refused() {
        let listing = browse_listing(Some("genre:../latest"));
        assert!(listing_path(&listing, 1).is_err());
    }

    #[test]
    fn results_are_ranked_from_the_exact_title_down_to_slug_matches() {
        let data = json!([
            {"title": "Reborn as a Sword God", "slug": "reborn-as-a-sword-god", "alternative_titles": ""},
            {"title": "Sword God", "slug": "sword-god", "alternative_titles": ""},
            {"title": "A God of Sword", "slug": "a-god-of-sword", "alternative_titles": ""},
            {"title": "Sword God Academy", "slug": "sword-god-academy", "alternative_titles": ""},
            {"title": "Kenshin", "slug": "kenshin", "alternative_titles": "The Sword God, Ken"},
            {"title": "Unrelated", "slug": "unrelated", "alternative_titles": ""},
            {"title": "Dao", "slug": "sword-and-god-dao", "alternative_titles": ""},
        ]);
        let page = search_page(&data, "  sword GOD ", 1).expect("index is a list");
        assert_eq!(
            keys(&page),
            [
                "sword-god",
                "sword-god-academy",
                "reborn-as-a-sword-god",
                "a-god-of-sword",
                "kenshin",
                "sword-and-god-dao",
            ]
        );
    }

    #[test]
    fn ranking_is_stable_and_paged_after_sorting() {
        let mut rows: Vec<Value> = (0..PAGE_SIZE + 3)
            .map(|index| json!({"title": format!("Tale of {index}"), "slug": format!("tale-{index}")}))
            .collect();
        rows.push(json!({"title": "Tale", "slug": "tale"}));
        let data = Value::Array(rows);
        let first = search_page(&data, "tale", 1).expect("index is a list");
        assert_eq!(first.entries.len(), PAGE_SIZE);
        assert!(first.has_next_page);
        assert_eq!(keys(&first)[0], "tale");
        assert_eq!(keys(&first)[1], "tale-0");
        let second = search_page(&data, "tale", 2).expect("index is a list");
        assert_eq!(keys(&second), ["tale-23", "tale-24", "tale-25", "tale-26"]);
        assert!(!second.has_next_page);
    }

    #[test]
    fn rows_without_a_usable_slug_never_match_and_a_slugless_index_is_an_error() {
        let data = json!([
            {"title": "Quiet", "slug": "bad/slug"},
            {"title": "Quiet two", "slug": "quiet-two"},
        ]);
        let page = search_page(&data, "quiet", 1).expect("one usable row");
        assert_eq!(keys(&page), ["quiet-two"]);
        assert!(search_page(&json!([{"title": "Quiet"}]), "quiet", 1).is_err());
        assert!(search_page(&json!({"unexpected": []}), "quiet", 1).is_err());
    }
}
