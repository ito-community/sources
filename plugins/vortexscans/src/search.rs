//! The archive's structured query endpoint supports sorting and combined filters.
use crate::{API, SIZE, catalog, invalid, json};
use ito_rs::Result;
use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SearchCapabilities,
};
use ito_rs::models::{FilterItem, MediaPageResult};
use url::Url;

fn choices(values: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        values
            .iter()
            .map(|(v, n)| ChoiceOption::new(*v, *n))
            .collect(),
    )
}

fn genres() -> Vec<(u64, String)> {
    serde_json::from_str(include_str!("fixtures/genres.json")).expect("bundled genre catalog")
}

pub fn capabilities() -> SearchCapabilities {
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE
            | SearchCapabilities::SORT_WITH_QUERY
            | SearchCapabilities::FILTERS_WITH_QUERY,
        sort: Some(Control::select(
            "sort",
            "Sort",
            choices(&[
                ("lastChapterAddedAt", "Latest chapters"),
                ("totalViews", "Most popular"),
                ("rating", "Top rated"),
                ("postTitle", "A–Z"),
            ]),
            Some("lastChapterAddedAt".into()),
        )),
        sections: vec![
            ControlSection::new("filters", "Filters")
                .control(Control::multi_select(
                    "genres",
                    "Genres",
                    OptionSource::inline(
                        genres()
                            .into_iter()
                            .map(|(id, name)| ChoiceOption::new(id.to_string(), name))
                            .collect(),
                    ),
                    vec![],
                ))
                .control(Control::select(
                    "type",
                    "Format",
                    choices(&[
                        ("MANGA", "Manga"),
                        ("MANHWA", "Manhwa"),
                        ("MANHUA", "Manhua"),
                    ]),
                    None,
                ))
                .control(Control::select(
                    "status",
                    "Status",
                    choices(&[
                        ("ONGOING", "Ongoing"),
                        ("COMPLETED", "Completed"),
                        ("HIATUS", "Hiatus"),
                    ]),
                    None,
                ))
                .control(Control::integer(
                    "min_chapters",
                    "Minimum chapters",
                    1,
                    20000,
                )),
        ],
    }
}

fn path(query: &str, page: i32, filters: &[FilterItem], genre: Option<&str>) -> Result<String> {
    let values = ControlValues::search(&capabilities(), filters)?;
    let order = values.select("sort")?.unwrap_or("lastChapterAddedAt");
    let mut url = Url::parse(&format!("{API}/query")).map_err(|_| invalid())?;
    let mut params = url.query_pairs_mut();
    params
        .append_pair("page", &page.max(1).to_string())
        .append_pair("perPage", &SIZE.to_string())
        .append_pair("view", "archive")
        .append_pair("searchTerm", query)
        .append_pair("orderBy", order)
        .append_pair(
            "orderDirection",
            if order == "postTitle" { "asc" } else { "desc" },
        )
        // NOVEL is a separate source kind; the archive endpoint otherwise includes novels.
        .append_pair(
            "seriesType",
            values.select("type")?.unwrap_or("MANGA,MANHWA,MANHUA"),
        );
    let ids = values.multi_select("genres")?.join(",");
    if let Some(genre) = genre {
        params.append_pair("genreIds", genre);
    } else if !ids.is_empty() {
        params.append_pair("genreIds", &ids);
    }
    if let Some(status) = values.select("status")? {
        params.append_pair("seriesStatus", status);
    }
    if let Some(minimum) = values.integer("min_chapters")? {
        params.append_pair("minChapters", &minimum.to_string());
    }
    drop(params);
    Ok(url.into())
}

pub fn browse(query: &str, page: i32, filters: &[FilterItem]) -> Result<MediaPageResult> {
    catalog(
        &json(&path(query, page, filters, None)?)?,
        page.max(1) as u64,
    )
}

fn genre_id(id: &str) -> Result<&str> {
    // Any numeric archive genre id is valid; the bundled catalog only feeds the filter choices.
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    Ok(id)
}

pub fn genre(id: &str, page: i32) -> Result<MediaPageResult> {
    let id = genre_id(id)?;
    catalog(&json(&path("", page, &[], Some(id))?)?, page.max(1) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::models::FilterValue;
    #[test]
    fn canonical_controls_encode_combined_query_without_novels() {
        ito_rs::controls::validate_capabilities(&capabilities()).expect("valid search controls");
        let filters = vec![
            FilterItem {
                type_name: "select".into(),
                name: "sort".into(),
                value: FilterValue::String("rating".into()),
            },
            FilterItem {
                type_name: "select".into(),
                name: "status".into(),
                value: FilterValue::String("ONGOING".into()),
            },
        ];
        let url = Url::parse(&path("demon & king", 2, &filters, Some("1")).expect("query URL"))
            .expect("URL");
        let params = url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params["searchTerm"], "demon & king");
        assert_eq!(params["orderBy"], "rating");
        assert_eq!(params["genreIds"], "1");
        assert_eq!(params["seriesStatus"], "ONGOING");
        assert_eq!(params["seriesType"], "MANGA,MANHWA,MANHUA");
        let data = serde_json::from_str(include_str!("fixtures/search-filtered.json"))
            .expect("captured query");
        let page = catalog(&data, 1).expect("query result");
        assert!(!page.has_next_page);
        assert!(
            matches!(&page.entries[0],ito_rs::models::MediaEntry::Manga(m) if m.key=="legend-of-the-reincarnated-demon-god")
        );
    }

    #[test]
    fn genre_listing_accepts_numeric_ids_outside_bundled_catalog() {
        assert_eq!(genre_id("2990").expect("numeric id"), "2990");
        assert!(!genres().iter().any(|(id, _)| *id == 2990));
        assert!(genre_id("").is_err());
        assert!(genre_id("1,2").is_err());
        assert!(genre_id("+1").is_err());
    }

    #[test]
    fn filters_encode_genres_type_and_minimum_chapters_together() {
        let filters = vec![
            FilterItem {
                type_name: "multi_select".into(),
                name: "genres".into(),
                value: FilterValue::String(r#"["1","5"]"#.into()),
            },
            FilterItem {
                type_name: "select".into(),
                name: "type".into(),
                value: FilterValue::String("MANHWA".into()),
            },
            FilterItem {
                type_name: "integer".into(),
                name: "min_chapters".into(),
                value: FilterValue::String("25".into()),
            },
        ];
        let url = Url::parse(&path("", 3, &filters, None).expect("query URL")).expect("URL");
        let params = url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params["genreIds"], "1,5");
        assert_eq!(params["seriesType"], "MANHWA");
        assert_eq!(params["minChapters"], "25");
        assert_eq!(params["page"], "3");
        assert_eq!(params["perPage"], SIZE.to_string());
        assert_eq!(params["orderBy"], "lastChapterAddedAt");
        assert_eq!(params["orderDirection"], "desc");
    }
}
