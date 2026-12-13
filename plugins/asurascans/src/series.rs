//! Series data shared by the site's API and the home page islands.

use ito_rs::models::manga::{ContentRating, Manga, Status, Viewer};
use ito_rs::{Error, Result};
use serde::Deserialize;
use std::collections::HashSet;

use crate::{helpers, text};

#[derive(Debug, Deserialize)]
pub struct Genre {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct Series {
    pub slug: String,
    pub title: String,
    #[serde(default, alias = "cover_url")]
    pub cover: Option<String>,
    #[serde(default, alias = "banner_url")]
    pub banner: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "type")]
    pub format: Option<String>,
    pub author: Option<String>,
    pub artist: Option<String>,
    pub rating: Option<f64>,
    pub release_year: Option<i32>,
    pub chapter_count: Option<u32>,
    pub public_url: Option<String>,
    #[serde(default, deserialize_with = "nullable_genres")]
    pub genres: Vec<Genre>,
}

fn nullable_genres<'de, D>(deserializer: D) -> std::result::Result<Vec<Genre>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<Genre>>::deserialize(deserializer)?.unwrap_or_default())
}

impl Series {
    pub fn into_manga(self) -> Manga {
        let authors = self.author.and_then(|author| {
            let names: Vec<String> = author
                .split('/')
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != "_")
                .map(str::to_owned)
                .collect();
            (!names.is_empty()).then_some(names)
        });
        let tags: Vec<String> = self.genres.into_iter().map(|genre| genre.name).collect();
        Manga {
            url: Some(
                self.public_url
                    .filter(|url| url.starts_with("/comics/"))
                    .map(|url| format!("{}{url}", helpers::BASE_URL))
                    .unwrap_or_else(|| helpers::get_manga_url(&self.slug)),
            ),
            key: self.slug,
            title: self.title,
            cover: self.cover.filter(|cover| !cover.is_empty()),
            authors,
            artist: self
                .artist
                .filter(|name| !name.trim().is_empty() && name != "_"),
            description: self
                .description
                .map(|html| text::html_to_text(&html))
                .filter(|text| !text.is_empty()),
            tags: (!tags.is_empty()).then_some(tags),
            status: match self.status.as_deref() {
                Some("ongoing") => Status::Ongoing,
                Some("completed") => Status::Completed,
                Some("hiatus") => Status::Hiatus,
                Some("dropped" | "axed") => Status::Cancelled,
                _ => Status::Unknown,
            },
            content_rating: ContentRating::Safe,
            nsfw: 0,
            // The site's "Mangatoon" type uses the same vertical-strip reader as manhwa/manhua.
            viewer: Viewer::Webtoon,
            chapters: None,
            catalog: None,
        }
    }
}

pub fn malformed() -> Error {
    Error::Host("Asura Scans returned invalid series data".into())
}

pub fn detail(body: &[u8]) -> Result<Series> {
    use serde_json::value::RawValue;

    fn present<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Option<&'de RawValue>, D::Error> {
        <&RawValue>::deserialize(deserializer).map(Some)
    }

    #[derive(Deserialize)]
    struct Envelope<'a> {
        #[serde(default, borrow, deserialize_with = "present")]
        series: Option<&'a RawValue>,
        #[serde(borrow)]
        data: Option<&'a RawValue>,
    }

    #[derive(Deserialize)]
    struct Wrapped<'a> {
        #[serde(borrow)]
        series: &'a RawValue,
    }

    let Envelope { series, data } = decode_detail_json(body)?;
    // Asura serves both layouts. A present top-level series remains authoritative,
    // even when malformed, rather than falling through to a different payload.
    let series = match (series, data) {
        (Some(series), _) => series,
        (None, Some(data)) => decode_detail_json::<Wrapped>(data.get().as_bytes())?.series,
        (None, None) => {
            return Err(Error::Host(format!(
                "Asura Scans series detail: missing series object{}",
                envelope_shape(body)
            )));
        }
    };
    decode_detail_json(series.get().as_bytes())
}

fn decode_detail_json<'de, T: Deserialize<'de>>(body: &'de [u8]) -> Result<T> {
    let mut decoder = serde_json::Deserializer::from_slice(body);
    let detail: T = serde_path_to_error::deserialize(&mut decoder).map_err(|error| {
        detail_decode_error(error.inner(), diagnostic_field(error.path()), body)
    })?;
    decoder
        .end()
        .map_err(|error| detail_decode_error(&error, "<root>", body))?;
    Ok(detail)
}

fn detail_decode_error(error: &serde_json::Error, field: &str, body: &[u8]) -> Error {
    // Serde can quote input values in its error. Translate known prefixes to fixed labels.
    let category = error.classify();
    let reason = if category == serde_json::error::Category::Data {
        let message = error.to_string();
        [
            ("missing field", "missing_field"),
            ("duplicate field", "duplicate_field"),
            ("invalid type", "wrong_type"),
            ("invalid value", "invalid_value"),
            ("invalid length", "invalid_length"),
        ]
        .into_iter()
        .find_map(|(prefix, label)| message.starts_with(prefix).then_some(label))
        .unwrap_or("schema_mismatch")
    } else {
        "invalid_json"
    };
    let shape = if field == "<root>" && category == serde_json::error::Category::Data {
        envelope_shape(body)
    } else {
        String::new()
    };
    Error::Host(format!(
        "Asura Scans series detail: JSON decode failed (category={category:?}, field={field}, reason={reason}, line={}, column={}{shape})",
        error.line(),
        error.column()
    ))
}

// Inspect only failed root-level decodes, and never echo unknown object keys or values.
fn envelope_shape(body: &[u8]) -> String {
    use serde_json::Value;
    use std::fmt::Write;

    fn kind(value: &Value) -> &'static str {
        match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    let mut shape = format!(", root={}", kind(&value));
    for key in [
        "series", "data", "result", "comic", "novel", "error", "message", "status", "success",
        "slug", "title",
    ] {
        if let Some(field) = value.get(key) {
            let _ = write!(shape, ", {key}={}", kind(field));
            if matches!(key, "data" | "result") {
                for nested in ["series", "comic", "novel", "slug", "title"] {
                    if let Some(field) = field.get(nested) {
                        let _ = write!(shape, ", {key}.{nested}={}", kind(field));
                    }
                }
            }
        }
    }
    shape
}

fn diagnostic_field(path: &serde_path_to_error::Path) -> &str {
    use serde_path_to_error::Segment;

    const FIELDS: &[&str] = &[
        "series", "slug", "title", "cover", "cover_url", "banner", "banner_url", "description",
        "status", "type", "author", "artist", "rating", "release_year", "chapter_count",
        "public_url", "genres", "name",
    ];

    path.iter()
        .rev()
        .find_map(|segment| match segment {
            Segment::Map { key } if FIELDS.contains(&key.as_str()) => Some(key.as_str()),
            _ => None,
        })
        .unwrap_or("<root>")
}

/// The API omits `has_more` when it is false and sends `data: null` for an empty result.
pub fn page(body: &[u8]) -> Result<ito_rs::models::manga::PageResult> {
    #[derive(Deserialize)]
    struct Meta {
        #[serde(default)]
        has_more: bool,
    }
    #[derive(Deserialize)]
    struct Response {
        data: Option<Vec<serde_json::Value>>,
        meta: Meta,
    }
    let response: Response = serde_json::from_slice(body).map_err(|_| malformed())?;
    let mut seen = HashSet::new();
    let entries = response
        .data
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| serde_json::from_value::<Series>(row).ok())
        .filter(|series| !series.slug.is_empty() && seen.insert(series.slug.clone()))
        .map(Series::into_manga)
        .collect();
    Ok(ito_rs::models::manga::PageResult {
        entries,
        has_next_page: response.meta.has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::catalog::validate_manga;

    #[test]
    fn real_details_separate_authors_and_artist_and_clean_the_synopsis() {
        let series = detail(include_bytes!("fixtures/series_detail.json")).expect("series detail");
        assert_eq!(
            series.banner.as_deref(),
            Some("https://cdn.asurascans.com/asura-images/banners/damn-reincarnation.251aad.webp")
        );
        let manga = series.into_manga();
        assert_eq!(manga.key, "damn-reincarnation");
        assert_eq!(
            manga.authors,
            Some(vec!["Park Jungyeol".into(), "wooden horse".into()])
        );
        assert_eq!(manga.artist.as_deref(), Some("Terapin Studio"));
        assert!(
            manga
                .description
                .as_ref()
                .is_some_and(|s| s.starts_with("Hamel, a warrior") && !s.contains("<p>"))
        );
        assert!(matches!(manga.status, Status::Ongoing));
        assert!(
            manga
                .tags
                .as_ref()
                .expect("genres")
                .contains(&"Reincarnation".into())
        );
        validate_manga(&manga).expect("valid detail");
    }

    #[test]
    fn detail_tells_which_field_failed_without_exposing_the_received_value() {
        let error = detail(
            br#"{"series":{"slug":"sample","title":"Sample","rating":"redacted-response-value"}}"#,
        )
        .expect_err("the rating must be numeric")
        .to_string();
        assert!(error.contains("category=Data, field=rating"));
        assert!(!error.contains("redacted-response-value"));
    }

    #[test]
    fn detail_distinguishes_truncated_json_from_bad_schema_and_rejects_trailing_data() {
        let truncated = detail(br#"{"series":"#)
            .expect_err("partial JSON")
            .to_string();
        assert!(truncated.contains("category=Eof"));
        let trailing = detail(br#"{"series":{"slug":"sample","title":"Sample"}} true"#)
            .expect_err("trailing input")
            .to_string();
        assert!(trailing.contains("category=Syntax, field=<root>"));
    }

    #[test]
    fn root_decode_error_reports_envelope_shape_without_leaking_unknown_fields() {
        let error = detail(
            br#"{"data":{"slug":"private-slug","title":"Private title"},"private-field":"private-value"}"#,
        )
        .expect_err("the API response has a different envelope")
        .to_string();
        assert!(error.contains("field=<root>, reason=missing_field"));
        assert!(error.contains("root=object, slug=string, title=string"));
        assert!(!error.contains("private"));
    }

    #[test]
    fn decodes_asura_wrapped_detail_with_typed_metadata() {
        let body = br#"{"data":{"series":{"slug":"the-three-genius-siblings-of-wudang","title":"The Three Genius Siblings of Wudang","chapter_count":6,"genres":[{"name":"Murim"}]}}}"#;
        let series = detail(body).expect("wrapped series detail");
        assert_eq!(series.chapter_count, Some(6));
        let manga = series.into_manga();
        assert_eq!(manga.key, "the-three-genius-siblings-of-wudang");
        assert_eq!(manga.tags, Some(vec!["Murim".into()]));
        validate_manga(&manga).expect("valid wrapped detail");
    }

    #[test]
    fn malformed_direct_detail_is_not_replaced_with_wrapped_detail() {
        let body = br#"{"series":null,"data":{"series":{"slug":"other","title":"Other"}}}"#;
        let error = detail(body).expect_err("the direct series is malformed");
        assert!(error.to_string().contains("category=Data"));
    }

    #[test]
    fn malformed_page_rows_do_not_discard_valid_series_or_pagination() {
        let result = page(br#"{
            "data": [
                {"slug": "first", "title": "First", "genres": [{"name": "Action"}]},
                {"slug": "bad", "title": 42, "genres": []},
                {"slug": "nullable", "title": "Nullable", "genres": null},
                {"slug": "bad-genres", "title": "Bad genres", "genres": [{"name": null}]},
                {"slug": "last", "title": "Last"}
            ],
            "meta": {"has_more": true}
        }"#).expect("page with malformed rows");
        assert_eq!(
            result.entries.iter().map(|entry| entry.key.as_str()).collect::<Vec<_>>(),
            ["first", "nullable", "last"]
        );
        assert!(result.has_next_page);
        assert_eq!(result.entries[0].tags, Some(vec!["Action".into()]));
        assert_eq!(result.entries[1].tags, None);
        for entry in &result.entries {
            validate_manga(entry).expect("valid surviving row");
        }
    }

    #[test]
    fn pagination_handles_the_omitted_false_flag_and_null_results() {
        let first = page(include_bytes!("fixtures/series_list.json")).expect("first page");
        assert_eq!(first.entries.len(), 3);
        assert!(first.has_next_page);
        assert_eq!(first.entries[0].key, "overgeared");
        let last = page(include_bytes!("fixtures/series_list_last_page.json")).expect("last page");
        assert!(!last.has_next_page);
        assert_eq!(last.entries.len(), 2);
        assert_eq!(last.entries[0].authors, None);
        let empty = page(br#"{"data":null,"meta":{"per_page":20}}"#).expect("empty results");
        assert!(empty.entries.is_empty());
        assert!(!empty.has_next_page);
        for manga in first.entries.iter().chain(&last.entries) {
            validate_manga(manga).expect("valid result");
        }
        assert!(page(b"{}").is_err());
    }
}
