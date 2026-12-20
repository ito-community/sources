use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, OptionSource, SearchCapabilities, SettingsForm,
};
use ito_rs::models::{FilterItem, FilterValue};
use ito_rs::{Error, Result};
use serde::Deserialize;

use crate::{PAGE_LIMIT, Scalar, api};

#[derive(Deserialize)]
pub struct OptionsResponse {
    pub data: Options,
}
#[derive(Deserialize)]
pub struct Options {
    #[serde(default)]
    types: Vec<Choice>,
    #[serde(default)]
    statuses: Vec<Choice>,
    #[serde(default)]
    content_ratings: Vec<Choice>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    #[serde(default)]
    themes: Vec<Genre>,
    #[serde(default)]
    demographics: Vec<Genre>,
}
#[derive(Deserialize)]
struct Choice {
    value: String,
    label: String,
}
#[derive(Deserialize)]
pub struct Genre {
    id: Scalar,
    pub name: String,
}

impl Genre {
    /// The value the site's genre, theme and demographic filters take.
    pub fn code(&self) -> String {
        self.id.text()
    }
}

pub fn options() -> Result<OptionsResponse> {
    api::get("/filter-options", &[])
}

/// The site's own sort list (`/filter-options`), each value verified against `/titles`.
const SORTS: &[(&str, &str)] = &[
    ("relevance:desc", "Best match"),
    ("chapter_updated_at:desc", "Latest update"),
    ("created_at:desc", "Recently added"),
    ("title:asc", "Title (A–Z)"),
    ("title:desc", "Title (Z–A)"),
    ("year:desc", "Year (newest)"),
    ("year:asc", "Year (oldest)"),
    ("score:desc", "Highest rated"),
    ("trending:desc", "Trending"),
    ("views_7d:desc", "Most viewed · 7 days"),
    ("views_30d:desc", "Most viewed · 30 days"),
    ("views_total:desc", "Most viewed · all time"),
    ("follows_total:desc", "Most followed"),
];

/// Chapter languages the API accepts for `languages[]` and the chapter list `language`.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("es", "Spanish"),
    ("es-la", "Spanish (Latin America)"),
    ("fr", "French"),
    ("ja", "Japanese"),
    ("pt", "Portuguese"),
    ("pt-br", "Portuguese (Brazil)"),
];

/// "Best match" ranks a typed query; with no query the site lists the latest updates (see `params`).
const DEFAULT_SORT: &str = "relevance:desc";
const BROWSE_SORT: &str = "chapter_updated_at:desc";

const MATCH_MODES: &[(&str, &str)] = &[("and", "All selected"), ("or", "Any selected")];

fn fixed(items: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        items
            .iter()
            .map(|(value, label)| ChoiceOption::new(*value, *label))
            .collect(),
    )
}

pub fn capabilities() -> Result<SearchCapabilities> {
    Ok(build_capabilities(options()?.data))
}

fn build_capabilities(options: Options) -> SearchCapabilities {
    let mut result = SearchCapabilities::new();
    result.flags = SearchCapabilities::BROWSE
        | SearchCapabilities::SORT_WITH_QUERY
        | SearchCapabilities::FILTERS_WITH_QUERY;
    result.sort = Some(Control::select(
        "sort",
        "Sort",
        fixed(SORTS),
        Some(DEFAULT_SORT.into()),
    ));
    let choices = |items: Vec<Choice>| {
        OptionSource::inline(
            items
                .into_iter()
                .map(|item| ChoiceOption::new(item.value, item.label))
                .collect(),
        )
    };
    let tags = |items: Vec<Genre>| {
        OptionSource::inline(
            items
                .into_iter()
                .map(|genre| ChoiceOption::new(genre.code(), genre.name))
                .collect(),
        )
    };
    let genre_options: Vec<ChoiceOption> = options
        .genres
        .into_iter()
        .map(|genre| ChoiceOption::new(genre.code(), genre.name))
        .collect();
    result.sections = vec![
        ControlSection::new("filters", "Filters")
            .control(Control::multi_select(
                "types",
                "Type",
                choices(options.types),
                Vec::new(),
            ))
            .control(Control::multi_select(
                "statuses",
                "Status",
                choices(options.statuses),
                Vec::new(),
            ))
            .control(Control::multi_select(
                "content_ratings",
                "Content rating",
                choices(options.content_ratings),
                Vec::new(),
            ))
            .control(Control::multi_select(
                "genres_in",
                "Genres",
                OptionSource::inline(genre_options.clone()),
                Vec::new(),
            ))
            .control(Control::select(
                "genres_mode",
                "Genre matching",
                fixed(MATCH_MODES),
                Some("and".into()),
            ))
            .control(Control::multi_select(
                "genres_ex",
                "Exclude genres",
                OptionSource::inline(genre_options),
                Vec::new(),
            ))
            .control(Control::multi_select(
                "theme_ids",
                "Themes",
                tags(options.themes),
                Vec::new(),
            ))
            .control(Control::select(
                "theme_mode",
                "Theme matching",
                fixed(MATCH_MODES),
                Some("and".into()),
            ))
            .control(Control::multi_select(
                "demographics",
                "Demographic",
                tags(options.demographics),
                Vec::new(),
            ))
            .control(Control::multi_select(
                "languages",
                "Available in",
                fixed(LANGUAGES),
                Vec::new(),
            ))
            .control(Control::integer_range("year", "Release year", 1, 9999))
            .control(Control::integer("min_chap", "Minimum chapters", 1, 20_000)),
    ];
    result
}

pub fn settings() -> SettingsForm {
    SettingsForm::new(vec![ControlSection::new("reading", "Reading").control(
        Control::select("languages", "Content language", fixed(LANGUAGES), None).summary(
            "Choose a chapter language, or leave empty to use the app's preferred languages.",
        ),
    )])
}

pub fn params(query: &str, page: i32, filters: Vec<FilterItem>) -> Result<Vec<(String, String)>> {
    let mut params = vec![
        ("page".into(), page.max(1).to_string()),
        ("limit".into(), PAGE_LIMIT.to_string()),
    ];
    if !query.is_empty() {
        params.push(("keyword".into(), query.into()));
    }
    let mut sort = DEFAULT_SORT.to_string();
    for filter in filters {
        let FilterValue::String(value) = filter.value else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        match filter.name.as_str() {
            "sort" => {
                if !SORTS.iter().any(|(sort, _)| *sort == value) {
                    return Err(Error::Host("Unsupported sort".into()));
                }
                sort = value;
            }
            "genres_mode" | "theme_mode" => {
                if !MATCH_MODES.iter().any(|(mode, _)| *mode == value) {
                    return Err(Error::Host("Unsupported match mode".into()));
                }
                // "and" is the site's default and is never sent.
                if value == "or" {
                    params.push((filter.name, value));
                }
            }
            "min_chap" => {
                let count: u32 = value
                    .parse()
                    .map_err(|_| Error::Host("Invalid chapter count".into()))?;
                params.push(("min_chap".into(), count.to_string()));
            }
            "types" | "statuses" | "content_ratings" | "genres_in" | "genres_ex" | "theme_ids"
            | "demographics" | "languages" => {
                let values: Vec<String> = serde_json::from_str(&value)
                    .map_err(|_| Error::Host("Invalid filter selection".into()))?;
                let key = format!("{}[]", filter.name);
                for value in values {
                    params.push((key.clone(), value));
                }
            }
            "year" => {
                let (from, to): (Option<i32>, Option<i32>) = serde_json::from_str(&value)
                    .map_err(|_| Error::Host("Invalid year range".into()))?;
                if let Some(year) = from {
                    params.push(("year_from".into(), year.to_string()));
                }
                if let Some(year) = to {
                    params.push(("year_to".into(), year.to_string()));
                }
            }
            _ => {}
        }
    }
    // Without a query there is nothing to rank, so best match falls back to the site's browse order.
    if query.is_empty() && sort == DEFAULT_SORT {
        sort = BROWSE_SORT.into();
    }
    let (field, direction) = sort
        .split_once(':')
        .expect("validated sort has a direction");
    params.push((format!("order[{field}]"), direction.into()));
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn filter(name: &str, value: &str) -> FilterItem {
        FilterItem {
            type_name: "multiselect".into(),
            name: name.into(),
            value: FilterValue::String(value.into()),
        }
    }
    #[test]
    fn combined_query_filters_use_verified_wire_keys() {
        let p = params(
            "solo",
            2,
            vec![
                filter("sort", "year:asc"),
                filter("types", r#"["manhwa","manga"]"#),
                filter("statuses", r#"["finished"]"#),
                filter("content_ratings", r#"["safe"]"#),
                filter("genres_in", r#"["1"]"#),
            ],
        )
        .unwrap();
        assert!(p.contains(&("keyword".into(), "solo".into())));
        assert!(p.contains(&("order[year]".into(), "asc".into())));
        assert_eq!(p.iter().filter(|(key, _)| key == "types[]").count(), 2);
        assert!(p.contains(&("content_ratings[]".into(), "safe".into())));
        let signed = crate::sign::query(&p);
        assert!(signed.contains("types%5B%5D=manhwa"));
        assert!(signed.contains("genres_in%5B%5D=1"));
    }
    #[test]
    fn browse_omits_keyword_and_invalid_sort_is_rejected() {
        assert!(
            !params("", 1, Vec::new())
                .unwrap()
                .iter()
                .any(|(key, _)| key == "keyword")
        );
        assert!(params("", 1, vec![filter("sort", "made_up:desc")]).is_err());
        assert!(params("", 1, vec![filter("genres_mode", "xor")]).is_err());
        assert!(params("", 1, vec![filter("min_chap", "-3")]).is_err());
        assert!(params("", 1, vec![filter("types", "not JSON")]).is_err());
    }
    #[test]
    fn real_filter_catalog_produces_genre_controls() {
        let options: OptionsResponse =
            serde_json::from_str(include_str!("../fixtures/filter-options.json")).unwrap();
        let caps = build_capabilities(options.data);
        assert_eq!(caps.flags & SearchCapabilities::SUGGESTIONS, 0);
        let ito_rs::controls::ControlKind::MultiSelect(control) =
            &caps.sections[0].controls[3].kind
        else {
            panic!("expected genre multiselect")
        };
        let OptionSource::Inline(genres) = &control.options else {
            panic!("expected inline genres")
        };
        assert!(
            genres
                .iter()
                .any(|genre| genre.value == "268931" && genre.label == "Mature")
        );
        let ito_rs::controls::ControlKind::MultiSelect(control) =
            &caps.sections[0].controls[1].kind
        else {
            panic!("expected status multiselect")
        };
        let OptionSource::Inline(statuses) = &control.options else {
            panic!("expected inline statuses")
        };
        assert!(statuses.iter().any(|status| status.value == "finished"));
        assert_eq!(caps.sections[0].controls.len(), 12);
        ito_rs::controls::limits::validate_capabilities(&caps).unwrap();
        ito_rs::controls::limits::validate_form(&settings()).unwrap();
    }

    #[test]
    fn default_sort_depends_on_whether_there_is_a_query() {
        let key = "order[chapter_updated_at]".to_string();
        let browse = params("", 1, Vec::new()).unwrap();
        assert!(browse.contains(&(key.clone(), "desc".into())));
        // A typed query without an explicit sort is ranked by best match.
        let query = params("solo", 1, Vec::new()).unwrap();
        assert!(query.contains(&("order[relevance]".into(), "desc".into())));
        assert!(!query.iter().any(|(k, _)| *k == key));
        // An explicit sort replaces the browse default instead of adding to it.
        let sorted = params("", 1, vec![filter("sort", "score:desc")]).unwrap();
        assert!(sorted.contains(&("order[score]".into(), "desc".into())));
        assert_eq!(
            sorted
                .iter()
                .filter(|(k, _)| k.starts_with("order["))
                .count(),
            1
        );
    }

    #[test]
    fn modes_languages_and_chapter_count_use_verified_wire_keys() {
        let p = params(
            "",
            1,
            vec![
                filter("genres_mode", "or"),
                filter("theme_mode", "and"),
                filter("languages", r#"["ja","es-la"]"#),
                filter("min_chap", "500"),
            ],
        )
        .unwrap();
        assert!(p.contains(&("genres_mode".into(), "or".into())));
        // "and" is the site's default and is not sent.
        assert!(!p.iter().any(|(k, _)| k == "theme_mode"));
        assert_eq!(p.iter().filter(|(k, _)| k == "languages[]").count(), 2);
        assert!(p.contains(&("min_chap".into(), "500".into())));
    }

    #[test]
    fn year_bounds_and_exclusions_combine_with_query() {
        let p = params(
            "Gun X Clover",
            1,
            vec![
                filter("year", "[2000,2020]"),
                filter("genres_ex", "[\"1\"]"),
                filter("theme_ids", "[\"268935\"]"),
                filter("demographics", "[\"268919\"]"),
            ],
        )
        .unwrap();
        for (key, value) in [
            ("year_from", "2000"),
            ("year_to", "2020"),
            ("genres_ex[]", "1"),
            ("theme_ids[]", "268935"),
            ("demographics[]", "268919"),
        ] {
            assert!(
                p.contains(&(key.to_string(), value.to_string())),
                "{key} must reach the API"
            );
        }
    }
}
