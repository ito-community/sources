//! Browse controls retain the exact names and values offered by the site's form.
use crate::{BASE_URL, http, markup};
use ito_rs::{
    Error, Result,
    controls::{ChoiceOption, Control, ControlSection, OptionSource, SearchCapabilities},
    models::{FilterItem, FilterValue},
};

pub fn capabilities(html: &str) -> Result<SearchCapabilities> {
    let mut caps = SearchCapabilities::new();
    caps.flags = SearchCapabilities::BROWSE;
    let mut section = ControlSection::new("browse", "Browse filters");
    let mut cursor = html;
    while let Some(select) = markup::next_element(cursor, "select", |t| t.has_class("hk-select")) {
        cursor = select.after;
        let Some(name) = select.tag.attr("name") else {
            continue;
        };
        if !matches!(
            name.as_str(),
            "type" | "status" | "season" | "year" | "score" | "language" | "age" | "sort"
        ) {
            continue;
        }
        let mut options = Vec::new();
        let mut option_cursor = select.inner;
        while let Some(option) = markup::next_element(option_cursor, "option", |_| true) {
            option_cursor = option.after;
            if let Some(value) = option.tag.attr("value").filter(|v| !v.is_empty()) {
                options.push(ChoiceOption::new(value, markup::text(option.inner)));
            }
        }
        let title = match name.as_str() {
            "type" => "Type",
            "status" => "Status",
            "season" => "Season",
            "year" => "Year",
            "score" => "Minimum score",
            "language" => "Language",
            "age" => "Age rating",
            _ => "Sort",
        };
        let control = Control::select(
            name.clone(),
            title,
            OptionSource::inline(options),
            (name == "sort").then(|| "latest".into()),
        );
        if name == "sort" {
            caps.sort = Some(control);
        } else {
            section.controls.push(control);
        }
    }
    let options: Vec<_> = markup::tags(html)
        .filter(|t| t.name == "input" && t.attr("name").as_deref() == Some("genres[]"))
        .filter_map(|t| t.attr("value"))
        .map(|v| ChoiceOption::new(v.clone(), v))
        .collect();
    if !options.is_empty() {
        let mut control = Control::multi_select(
            "genres",
            "Genres",
            OptionSource::inline(options),
            Vec::new(),
        );
        if let ito_rs::controls::ControlKind::MultiSelect(multi) = &mut control.kind {
            multi.max_selected = Some(5);
        }
        section.controls.push(control);
    }
    if section.controls.is_empty() {
        return Err(Error::Html("HiAnime browse form is missing".into()));
    }
    caps.sections.push(section);
    // /search is a separate text-only form: browse filters do not combine with a query.
    Ok(caps)
}

pub fn browse_url(page: i32, filters: &[FilterItem]) -> String {
    let mut url = format!("{BASE_URL}/browse?page={page}");
    for filter in filters {
        let FilterValue::String(value) = &filter.value else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if filter.name == "genres" {
            // Rich multi-select controls use a canonical JSON string array.
            if let Ok(genres) = serde_json::from_str::<Vec<String>>(value) {
                for genre in genres {
                    url.push_str(&format!("&genres%5B%5D={}", http::encode_query(&genre)));
                }
            }
        } else if matches!(
            filter.name.as_str(),
            "type" | "status" | "season" | "year" | "score" | "language" | "age" | "sort"
        ) {
            url.push_str(&format!("&{}={}", filter.name, http::encode_query(value)));
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_observed_browse_options_and_query_flags() {
        let caps = capabilities(include_str!("../tests/fixtures/browse.html")).expect("browse");
        ito_rs::controls::validate_capabilities_result(&caps).expect("valid browse controls");
        assert_eq!(caps.flags, SearchCapabilities::BROWSE);
        assert!(caps.sort.is_some());
        assert_eq!(caps.sections[0].controls.len(), 8);
        let genre = caps.sections[0].controls.last().expect("genres");
        let ito_rs::controls::ControlKind::MultiSelect(multi) = &genre.kind else {
            panic!("multi-select");
        };
        assert_eq!(multi.max_selected, Some(5));
        let OptionSource::Inline(options) = &multi.options else {
            panic!("inline");
        };
        assert!(options.iter().any(|o| o.value == "Action & Adventure"));
    }
    #[test]
    fn encodes_multiple_genres_and_ignores_unknown_fields() {
        let filters = [
            ("genres", "[\"Action & Adventure\",\"Sci-Fi\"]"),
            ("sort", "rating"),
            ("type", "TV"),
            ("secret", "no"),
        ]
        .into_iter()
        .map(|(name, value)| FilterItem {
            type_name: "select".into(),
            name: name.into(),
            value: FilterValue::String(value.into()),
        })
        .collect::<Vec<_>>();
        let url = browse_url(2, &filters);
        assert!(url.contains("genres%5B%5D=Action+%26+Adventure"));
        assert!(url.contains("&genres%5B%5D=Sci-Fi&sort=rating&type=TV"));
        assert!(!url.contains("secret"));
    }
}
