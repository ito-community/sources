use crate::dom::{attr, first_text, selector};
use crate::{cards, site};
use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SearchCapabilities,
    SearchSuggestion,
};
use ito_rs::models::{
    FilterItem,
    anime::{Anime, ContentRating, PageResult},
};
use ito_rs::{Error, Result};
use scraper::Html;
use std::collections::HashSet;

const FILTERS: &[(&str, &str, &str)] = &[
    ("genre", "Genres", "genre[]"),
    ("season", "Season", "season[]"),
    ("year", "Year", "year[]"),
    ("format", "Type", "term_type[]"),
    ("status", "Status", "status[]"),
    ("language", "Language", "language[]"),
    ("rating", "Content rating", "rating[]"),
    ("source", "Source material", "source[]"),
];

pub fn capabilities() -> Result<SearchCapabilities> {
    Ok(parse_capabilities(&site::get("/filter")?))
}

pub fn parse_capabilities(body: &str) -> SearchCapabilities {
    let doc = Html::parse_document(body);
    let mut section = ControlSection::new("filters", "Filters");
    for &(id, title, param) in FILTERS {
        let options = options(&doc, param);
        if !options.is_empty() {
            section = section.control(Control::multi_select(
                id,
                title,
                OptionSource::inline(options),
                vec![],
            ));
        }
    }
    section = section.control(Control::integer_range(
        "episodes",
        "Episode count",
        0,
        1_000_000,
    ));
    let sorts = options(&doc, "sort");
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE
            | SearchCapabilities::SORT_WITH_QUERY
            | SearchCapabilities::FILTERS_WITH_QUERY
            | SearchCapabilities::SUGGESTIONS,
        sort: (!sorts.is_empty()).then(|| {
            Control::select(
                "sort",
                "Sort",
                OptionSource::inline(sorts),
                Some("default".into()),
            )
        }),
        sections: vec![section],
    }
}

fn options(doc: &Html, param: &str) -> Vec<ChoiceOption> {
    let mut seen = HashSet::new();
    doc.select(&selector("form.filters input"))
        .filter(|n| attr(*n, "name") == Some(param))
        .filter_map(|node| {
            let value = attr(node, "value")?;
            if value.is_empty() || value.len() > 256 {
                return None;
            }
            let parent = node.parent().and_then(scraper::ElementRef::wrap)?;
            let label = first_text(parent, "label")?;
            if label.len() > 256 || !seen.insert(value) {
                return None;
            }
            Some(ChoiceOption::new(value, label))
        })
        .take(256)
        .collect()
}

pub fn search(query: &str, page: i32, filters: &[FilterItem]) -> Result<PageResult> {
    if filters.is_empty() {
        return fetch(&base_search_path(query, page), page);
    }
    let cap = capabilities()?;
    let values = ControlValues::search(&cap, filters)?;
    fetch(&search_path(query, page, &values)?, page)
}

fn base_search_path(query: &str, page: i32) -> String {
    format!(
        "/filter?keyword={}&page={}",
        site::encode(query.trim()),
        page.max(1)
    )
}

fn search_path(query: &str, page: i32, values: &ControlValues) -> Result<String> {
    let mut path = base_search_path(query, page);
    if let Some(sort) = values.select("sort")? {
        path.push_str(&format!("&sort={}", site::encode(sort)));
    }
    for &(id, _, param) in FILTERS {
        for value in values.multi_select(id)? {
            path.push_str(&format!("&{}={}", site::encode(param), site::encode(value)));
        }
    }
    let (min, max) = values.integer_range("episodes")?;
    if let Some(min) = min {
        path.push_str(&format!("&ep_min={min}"));
    }
    if let Some(max) = max {
        path.push_str(&format!("&ep_max={max}"));
    }
    Ok(path)
}

pub fn listing(id: &str, page: i32) -> Result<PageResult> {
    let valid = matches!(
        id,
        "latest-updated"
            | "new-release"
            | "most-viewed"
            | "status/not-yet-aired"
            | "status/currently-airing"
            | "status/finished-airing"
    ) || id
        .strip_prefix("genre/")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
        || id.strip_prefix("type/").is_some_and(|s| {
            !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        });
    if !valid {
        return Err(Error::Unsupported);
    }
    let mut result = fetch(&format!("/{id}?page={}", page.max(1)), page)?;
    mark_explicit_listing(id, &mut result.entries);
    Ok(result)
}

/// Every title on the site's Hentai and Erotica genre pages carries its 18+ badge.
fn mark_explicit_listing(id: &str, entries: &mut [Anime]) {
    if matches!(id, "genre/hentai" | "genre/erotica") {
        for entry in entries {
            entry.content_rating = ContentRating::Nsfw;
        }
    }
}

fn fetch(path: &str, page: i32) -> Result<PageResult> {
    let response = site::page_request(path).send()?;
    if page > 1 && response.status == 404 {
        return Ok(PageResult {
            entries: vec![],
            has_next_page: false,
        });
    }
    let (entries, has_next_page) = cards::page(&site::body(response)?);
    Ok(PageResult {
        entries,
        has_next_page,
    })
}

pub fn suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
    if query.trim().chars().count() < 2 {
        return Ok(vec![]);
    }
    let body = site::body(
        site::ajax_request(&format!(
            "/ajax/anime/search?keyword={}",
            site::encode(query.trim())
        ))
        .send()?,
    )?;
    let value: serde_json::Value = serde_json::from_str(&body).map_err(|_| Error::Unsupported)?;
    let html = value
        .get("result")
        .and_then(|v| v.get("html"))
        .and_then(|v| v.as_str())
        .ok_or(Error::Unsupported)?;
    Ok(parse_suggestions(html))
}

fn parse_suggestions(html: &str) -> Vec<SearchSuggestion> {
    let doc = Html::parse_fragment(html);
    let mut seen = std::collections::HashSet::new();
    doc.select(&selector("a.item"))
        .filter_map(|n| {
            let query = first_text(n, ".name")?;
            if !seen.insert(query.clone()) {
                return None;
            }
            let subtitle = first_text(n, ".meta");
            Some(SearchSuggestion { query, subtitle })
        })
        .take(10)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controls_come_from_actual_named_inputs_not_hidden_fields() {
        let html = r#"<form class="filters"><li><input name="sort" value="default"><label>Default</label></li><li><input name="genre[]" value="1"><label>Action</label></li><input name="type" value=""></form>"#;
        let cap = parse_capabilities(html);
        ito_rs::controls::validate_capabilities(&cap).unwrap();
        assert_eq!(cap.sections[0].controls[0].id, "genre");
        assert!(cap.flags & SearchCapabilities::SORT_WITH_QUERY != 0);
    }
    #[test]
    fn duplicate_oversized_and_excess_options_still_validate() {
        let mut html = String::from(r#"<form class="filters">"#);
        html.push_str(r#"<li><input name="genre[]" value="1"><label>Action</label></li><li><input name="genre[]" value="1"><label>Action again</label></li>"#);
        html.push_str(&format!(
            r#"<li><input name="genre[]" value="2"><label>{}</label></li>"#,
            "x".repeat(257)
        ));
        for n in 3..400 {
            html.push_str(&format!(
                r#"<li><input name="genre[]" value="{n}"><label>Genre {n}</label></li>"#
            ));
        }
        html.push_str("</form>");
        let cap = parse_capabilities(&html);
        ito_rs::controls::validate_capabilities(&cap).unwrap();
        let options = options(&Html::parse_document(&html), "genre[]");
        assert_eq!(options.len(), 256);
        assert_eq!(options[0].label, "Action");
        assert_eq!(options[1].value, "3");
    }
    #[test]
    fn only_explicit_genre_listings_are_marked_nsfw() {
        let mut entries = vec![cards::empty("a".into(), "A".into())];
        mark_explicit_listing("genre/action", &mut entries);
        assert!(matches!(entries[0].content_rating, ContentRating::Safe));
        mark_explicit_listing("genre/erotica", &mut entries);
        assert!(matches!(entries[0].content_rating, ContentRating::Nsfw));
        entries[0].content_rating = ContentRating::Safe;
        mark_explicit_listing("genre/hentai", &mut entries);
        assert!(matches!(entries[0].content_rating, ContentRating::Nsfw));
        assert_eq!(
            base_search_path(" one piece ", 0),
            "/filter?keyword=one+piece&page=1"
        );
    }
    #[test]
    fn suggestions_decode_names_and_deduplicate() {
        let html = r#"<a class="item"><div class="name">One &amp; Piece</div><div class="meta">TV 1999</div></a><a class="item"><div class="name">One &amp; Piece</div></a>"#;
        let items = parse_suggestions(html);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].query, "One & Piece");
        ito_rs::controls::validate_suggestions(&items).unwrap();
    }
}
