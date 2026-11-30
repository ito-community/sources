#![allow(dead_code)]
use serde::{Deserialize, Deserializer};

#[derive(Deserialize, Debug)]
pub struct ApiChapter {
    pub id: i32,
    pub chapter_name: String,
    pub chapter_slug: String,
    pub created_at: String,
    pub chapter_title: Option<String>,
    pub price: i32,
}

#[derive(Deserialize, Debug)]
pub struct SeriesResponse {
    pub data: Vec<ApiSeries>,
    pub meta: Meta,
}

#[derive(Deserialize, Debug)]
pub struct ApiSeries {
    pub id: i32,
    pub title: String,
    pub description: Option<String>,
    pub series_slug: String,
    pub thumbnail: String,
    pub status: String,
    pub tags: Option<Vec<String>>,
    /// Newest free chapters first. Absent or null on rows that do not carry them.
    #[serde(default)]
    pub free_chapters: Option<Vec<ApiHomeChapter>>,
    /// Chapters still behind the site's paywall, newest first.
    #[serde(default)]
    pub paid_chapters: Option<Vec<ApiHomeChapter>>,
}

/// A chapter as the home feed lists it. The API sends `index` as a string such as "25.0".
#[derive(Deserialize, Debug, Clone)]
pub struct ApiHomeChapter {
    #[serde(default, deserialize_with = "number_or_string")]
    pub index: Option<f64>,
    pub chapter_name: Option<String>,
    pub created_at: Option<String>,
}

/// One series from `/series/<slug>`. Every field is optional, so an unexpected shape drops only that
/// field rather than the whole lookup.
#[derive(Deserialize, Debug, Default)]
pub struct ApiSeriesDetail {
    pub title: Option<String>,
    pub thumbnail: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    #[serde(default, deserialize_with = "number_or_string")]
    pub rating: Option<f64>,
    #[serde(default, deserialize_with = "number_or_string")]
    pub release_year: Option<f64>,
}

/// Reads a JSON number or a numeric string; anything else is absent.
fn number_or_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
    .filter(|value: &f64| value.is_finite()))
}

#[derive(Deserialize, Debug)]
pub struct Meta {
    pub current_page: i32,
    pub last_page: i32,
    pub total: i32,
}
