//! The live site's advanced search form and autocomplete endpoint.
use crate::{encode, selector, text};
use ito_rs::{
    Error, Result,
    controls::{
        ChoiceOption, Control, ControlSection, OptionSource, SearchCapabilities, SearchSuggestion,
    },
    models::{FilterItem, FilterValue},
    net::Request,
};
use scraper::Html;

pub(super) fn capabilities(html: &str) -> Result<SearchCapabilities> {
    let root = Html::parse_document(html);
    let mut section = ControlSection::new("advanced", "Advanced search");
    let mut genres = Vec::new();
    for input in root.select(&selector(".search-advanced-form input[name='genre[]']")?) {
        let Some(value) = input
            .value()
            .attr("value")
            .filter(|value| crate::slug(value))
        else {
            continue;
        };
        let label = input
            .value()
            .attr("id")
            .and_then(|id| {
                root.select(&selector(&format!("label[for='{id}']")).ok()?)
                    .next()
            })
            .map(text)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if !label.is_empty()
            && !genres
                .iter()
                .any(|option: &ChoiceOption| option.value == value)
        {
            genres.push(ChoiceOption::new(value, label));
        }
    }
    if !genres.is_empty() {
        section = section.control(Control::multi_select(
            "genre",
            "Genres",
            OptionSource::inline(genres),
            vec![],
        ));
    }
    section = section
        .control(Control::multi_select(
            "status",
            "Status",
            OptionSource::inline(vec![
                ChoiceOption::new("on-going", "OnGoing"),
                ChoiceOption::new("end", "Completed"),
                ChoiceOption::new("canceled", "Canceled"),
                ChoiceOption::new("on-hold", "On Hold"),
                ChoiceOption::new("upcoming", "Upcoming"),
            ]),
            vec![],
        ))
        .control(Control::select(
            "op",
            "Genres condition",
            OptionSource::inline(vec![
                ChoiceOption::new("any", "OR (having one of selected genres)"),
                ChoiceOption::new("1", "AND (having all selected genres)"),
            ]),
            Some("any".into()),
        ))
        .control(Control::select(
            "adult",
            "Adult content",
            OptionSource::inline(vec![
                ChoiceOption::new("any", "All"),
                ChoiceOption::new("0", "None adult content"),
                ChoiceOption::new("1", "Only adult content"),
            ]),
            Some("any".into()),
        ));
    for (id, title) in [
        ("author", "Author"),
        ("artist", "Artist"),
        ("release", "Release year"),
    ] {
        section = section.control(Control::text(id, title, ""));
    }
    let mut caps = SearchCapabilities::new();
    caps.flags = SearchCapabilities::BROWSE
        | SearchCapabilities::SORT_WITH_QUERY
        | SearchCapabilities::FILTERS_WITH_QUERY
        | SearchCapabilities::SUGGESTIONS;
    caps.sort = Some(Control::select(
        "sort",
        "Order by",
        OptionSource::inline(vec![
            ChoiceOption::new("relevance", "Relevance"),
            ChoiceOption::new("latest", "Latest updates"),
            ChoiceOption::new("trending", "Trending"),
        ]),
        Some("relevance".into()),
    ));
    caps.sections.push(section);
    Ok(caps)
}

pub(super) fn fallback_capabilities() -> SearchCapabilities {
    let mut caps = SearchCapabilities::new();
    caps.flags = SearchCapabilities::BROWSE
        | SearchCapabilities::SORT_WITH_QUERY
        | SearchCapabilities::FILTERS_WITH_QUERY
        | SearchCapabilities::SUGGESTIONS;
    caps.sort = Some(Control::select(
        "sort",
        "Order by",
        OptionSource::inline(vec![
            ChoiceOption::new("relevance", "Relevance"),
            ChoiceOption::new("latest", "Latest updates"),
            ChoiceOption::new("trending", "Trending"),
        ]),
        Some("relevance".into()),
    ));
    caps.sections.push(
        ControlSection::new("advanced", "Advanced search")
            .control(Control::multi_select(
                "status",
                "Status",
                OptionSource::inline(vec![
                    ChoiceOption::new("on-going", "OnGoing"),
                    ChoiceOption::new("end", "Completed"),
                    ChoiceOption::new("canceled", "Canceled"),
                    ChoiceOption::new("on-hold", "On Hold"),
                    ChoiceOption::new("upcoming", "Upcoming"),
                ]),
                vec![],
            ))
            .control(Control::select(
                "op",
                "Genres condition",
                OptionSource::inline(vec![
                    ChoiceOption::new("any", "OR (having one of selected genres)"),
                    ChoiceOption::new("1", "AND (having all selected genres)"),
                ]),
                Some("any".into()),
            ))
            .control(Control::select(
                "adult",
                "Adult content",
                OptionSource::inline(vec![
                    ChoiceOption::new("any", "All"),
                    ChoiceOption::new("0", "None adult content"),
                    ChoiceOption::new("1", "Only adult content"),
                ]),
                Some("any".into()),
            ))
            .control(Control::text("author", "Author", ""))
            .control(Control::text("artist", "Artist", ""))
            .control(Control::text("release", "Year of Released", "")),
    );
    caps
}

pub(super) fn path(query: &str, page: i32, filters: &[FilterItem]) -> Result<String> {
    let mut path = crate::listing_path(page, Some(query))?;
    for filter in filters {
        if !matches!(
            filter.name.as_str(),
            "genre" | "status" | "sort" | "op" | "adult" | "author" | "artist" | "release"
        ) {
            continue;
        }
        let FilterValue::String(value) = &filter.value else {
            return Err(Error::Unsupported);
        };
        match filter.name.as_str() {
            "genre" | "status" => {
                let values: Vec<String> =
                    serde_json::from_str(value).map_err(|_| Error::Unsupported)?;
                for value in values {
                    if !crate::slug(&value) {
                        return Err(Error::Unsupported);
                    }
                    if filter.name == "status"
                        && !["on-going", "end", "canceled", "on-hold", "upcoming"]
                            .contains(&value.as_str())
                    {
                        return Err(Error::Unsupported);
                    }
                    path.push_str(&format!("&{}%5B%5D={}", filter.name, encode(&value)));
                }
            }
            "sort" if ["relevance", "latest", "trending"].contains(&value.as_str()) => {
                if value != "relevance" {
                    path.push_str(&format!("&m_orderby={value}"));
                }
            }
            "op" if ["any", "1"].contains(&value.as_str()) => {
                if value == "1" {
                    path.push_str("&op=1");
                }
            }
            "adult" if ["any", "0", "1"].contains(&value.as_str()) => {
                if value != "any" {
                    path.push_str(&format!("&adult={value}"));
                }
            }
            "author" | "artist" | "release" => {
                if !value.is_empty() {
                    path.push_str(&format!("&{}={}", filter.name, encode(value)));
                }
            }
            _ => return Err(Error::Unsupported),
        }
    }
    Ok(path)
}

fn suggestions(json: &[u8]) -> Result<Vec<SearchSuggestion>> {
    let value: serde_json::Value = serde_json::from_slice(json)
        .map_err(|_| Error::Host("ManhuaPlus returned invalid suggestions".into()))?;
    if value["success"] != true {
        return Ok(vec![]);
    }
    let rows = value["data"]
        .as_array()
        .ok_or_else(|| Error::Host("ManhuaPlus suggestions were not found".into()))?;
    let mut out = Vec::new();
    for row in rows {
        if row["url"].as_str().and_then(crate::series_path).is_none() {
            continue;
        }
        let Some(title) = row["title"].as_str() else {
            continue;
        };
        let title = text_fragment(title)
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if title.is_empty()
            || title.len() > 256
            || out.iter().any(|old: &SearchSuggestion| old.query == title)
        {
            continue;
        }
        out.push(SearchSuggestion {
            query: title,
            subtitle: None,
        });
        if out.len() == 10 {
            break;
        }
    }
    Ok(out)
}
fn text_fragment(value: &str) -> String {
    Html::parse_fragment(value)
        .root_element()
        .text()
        .collect::<String>()
}

pub(super) fn suggest(query: &str) -> Result<Vec<SearchSuggestion>> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    let mut request = Request::post(format!("{}/wp-admin/admin-ajax.php", crate::ORIGIN));
    request
        .header("Referer", crate::REFERER)
        .header("User-Agent", crate::USER_AGENT)
        .header("Content-Type", "application/x-www-form-urlencoded");
    request.body(format!("action=wp-manga-search-manga&title={}", encode(query)).as_bytes());
    let response = request.send()?;
    if !(200..300).contains(&response.status) {
        return Err(Error::Server(
            "ManhuaPlus autocomplete request failed".into(),
        ));
    }
    suggestions(&response.body)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn filter(name: &str, value: &str) -> FilterItem {
        FilterItem {
            name: name.into(),
            type_name: "string".into(),
            value: FilterValue::String(value.into()),
        }
    }
    #[test]
    fn combines_observed_query_filters_and_pagination() {
        let path = path(
            "martial & peak",
            2,
            &[
                filter("genre", r#"["action","martial-arts"]"#),
                filter("status", r#"["on-going"]"#),
                filter("sort", "trending"),
                filter("author", "Momo (Ii)"),
                filter("adult", "0"),
            ],
        )
        .unwrap();
        assert!(path.starts_with("/page/2/?s=martial%20%26%20peak&post_type=wp-manga"));
        assert!(path.contains("genre%5B%5D=action&genre%5B%5D=martial-arts"));
        assert!(path.contains("status%5B%5D=on-going&m_orderby=trending"));
        assert!(path.contains("author=Momo%20%28Ii%29&adult=0"));
        assert!(super::path("", 1, &[filter("sort", "invented")]).is_err());
        assert!(super::path("", 1, &[filter("genre", "not-json")]).is_err());
    }
    #[test]
    fn observed_form_and_autocomplete() {
        let caps = capabilities(include_str!("../tests/fixtures/search.html")).unwrap();
        assert_eq!(caps.sections[0].controls.len(), 7);
        ito_rs::controls::validate_capabilities_result(&caps).unwrap();
        let rows = suggestions(include_bytes!("../tests/fixtures/suggestions.json")).unwrap();
        assert_eq!(rows[0].query, "Martial Peak");
        assert!(rows.iter().any(|row| row.query == "Magic Emperor"));
        assert!(
            suggestions(br#"{"success":false,"data":[]}"#)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn unknown_filters_are_ignored_but_capability_fallback_is_valid() {
        assert!(path("", 1, &[filter("other", "garbage")]).is_ok());
        let fallback = fallback_capabilities();
        ito_rs::controls::validate_capabilities_result(&fallback).unwrap();
        assert!(
            fallback.sections[0]
                .controls
                .iter()
                .all(|control| control.id != "genre")
        );
    }
}
