use ito_rs::Result;
use ito_rs::catalog::MAX_ABS_DATE;
use ito_rs::env;
use ito_rs::export_manga_plugin;
use ito_rs::models::featured::HomeFeatures;
use ito_rs::models::manga::{Chapter, ContentRating, Manga, PageResult, Status, Viewer};
use ito_rs::models::{
    ContentKind, FilterItem, HomeLayout, LinkValue, Listing, Page, PageContent, Setting,
    SettingsSchema,
};
use ito_rs::provider::MangaProvider;
use serde::Deserialize;
use std::collections::HashMap;

mod api;
mod body;
mod home;
mod keys;
mod search;
mod sign;

use api::Call;

const BASE_URL: &str = "https://mangafire.to";
const PAGE_LIMIT: i32 = 30;
/// Trending windows the site offers, in days.
const TRENDING_DAYS: [i32; 3] = [1, 7, 30];
/// Most rows `/titles/top` returns in one answer; it has no paging.
const TOP_TITLES_MAX: i32 = 50;

/// A list response: `data` holds the rows (older saved responses call them `items`).
#[derive(Deserialize)]
struct ApiResponse<T> {
    #[serde(alias = "items")]
    data: Vec<T>,
    meta: Option<ApiMeta>,
}

#[derive(Deserialize)]
struct ApiMeta {
    #[serde(default, alias = "hasNext", alias = "has_next")]
    has_more: bool,
    #[serde(default, alias = "lastPage")]
    last_page: Option<i32>,
}

/// A value the site sends as either a string or a number.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Scalar {
    Text(String),
    Number(f64),
}

impl Scalar {
    fn text(&self) -> String {
        match self {
            Scalar::Text(text) => text.clone(),
            Scalar::Number(number) if number.fract() == 0.0 && number.abs() < 1e15 => {
                format!("{}", *number as i64)
            }
            Scalar::Number(number) => number.to_string(),
        }
    }

    fn number(&self) -> Option<f64> {
        match self {
            Scalar::Text(text) => text.trim().parse().ok(),
            Scalar::Number(number) => Some(*number),
        }
    }
}

#[derive(Clone, Deserialize)]
struct ApiManga {
    #[serde(default)]
    hid: Option<String>,
    #[serde(default)]
    id: Option<Scalar>,
    #[serde(default)]
    slug: Option<String>,
    title: String,
    poster: Option<ApiPoster>,
    #[serde(rename = "type")]
    manga_type: Option<String>,
    status: Option<String>,
    year: Option<i32>,
    #[serde(default, alias = "latestChapter")]
    latest_chapter: Option<Scalar>,
    #[serde(default, alias = "chapterUpdatedAt")]
    chapter_updated_at: Option<Scalar>,
}

impl ApiManga {
    /// The site's short series code, which names the series everywhere in the API.
    fn key(&self) -> String {
        self.hid
            .clone()
            .or_else(|| self.id.as_ref().map(Scalar::text))
            .unwrap_or_default()
    }

    fn latest(&self) -> Option<f64> {
        self.latest_chapter.as_ref().and_then(Scalar::number)
    }

    /// Display text for the last update, when the site sends one.
    fn updated_caption(&self) -> Option<String> {
        match &self.chapter_updated_at {
            Some(Scalar::Text(text)) if !text.is_empty() => Some(text.clone()),
            _ => None,
        }
    }
}

/// Cover sizes, or a single address.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum ApiPoster {
    Sizes {
        small: Option<String>,
        medium: Option<String>,
        large: Option<String>,
    },
    Url(String),
}

impl ApiPoster {
    fn cover(self) -> Option<String> {
        match self {
            ApiPoster::Sizes {
                small,
                medium,
                large,
            } => large.or(medium).or(small),
            ApiPoster::Url(url) => Some(url),
        }
    }
}

#[derive(Deserialize)]
struct ApiDetailsResponse {
    data: ApiMangaDetails,
}

#[derive(Deserialize)]
struct ApiMangaDetails {
    title: String,
    #[serde(rename = "type")]
    manga_type: Option<String>,
    status: Option<String>,
    poster: Option<ApiPoster>,
    #[serde(default, alias = "synopsisHtml")]
    synopsis_html: Option<String>,
    authors: Option<Vec<ApiEntity>>,
    genres: Option<Vec<ApiEntity>>,
    themes: Option<Vec<ApiEntity>>,
    artists: Option<Vec<ApiEntity>>,
    demographics: Option<Vec<ApiEntity>>,
    #[serde(default, alias = "contentRating")]
    content_rating: Option<String>,
    year: Option<i32>,
    rating: Option<ApiRating>,
}

/// A named tag, author or artist.
#[derive(Deserialize)]
#[serde(untagged)]
enum ApiEntity {
    Named {
        #[serde(alias = "title")]
        name: String,
    },
    Plain(String),
}

impl ApiEntity {
    fn into_name(self) -> String {
        match self {
            ApiEntity::Named { name } | ApiEntity::Plain(name) => name,
        }
    }
}

/// The average score, alone or with its vote count.
#[derive(Deserialize)]
#[serde(untagged)]
enum ApiRating {
    Detailed { average: Option<f64> },
    Number(f64),
}

impl ApiRating {
    fn average(&self) -> Option<f64> {
        match self {
            ApiRating::Detailed { average } => *average,
            ApiRating::Number(value) => Some(*value),
        }
    }
}

#[derive(Deserialize)]
struct ApiChapter {
    id: Scalar,
    #[serde(default)]
    number: Option<Scalar>,
    name: Option<String>,
    #[serde(default, alias = "createdAt")]
    created_at: Option<f64>,
}

#[derive(Deserialize)]
struct ApiPagesResponse {
    data: ApiChapterPages,
}

#[derive(Deserialize)]
struct ApiChapterPages {
    pages: ApiPageList,
}

/// The reader's images, either wrapped in `items` or as a bare list.
#[derive(Deserialize)]
#[serde(untagged)]
enum ApiPageList {
    Items { items: Vec<ApiPage> },
    List(Vec<ApiPage>),
}

impl ApiPageList {
    fn into_pages(self) -> Vec<ApiPage> {
        match self {
            ApiPageList::Items { items } | ApiPageList::List(items) => items,
        }
    }
}

#[derive(Deserialize)]
struct ApiPage {
    url: String,
}

struct MangaFire;

/// A series or chapter code is spliced into a request path, so it must be plain alphanumerics.
fn path_code(code: &str) -> Result<&str> {
    if !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(code)
    } else {
        Err(ito_rs::Error::Host("Unsupported MangaFire id".to_string()))
    }
}

const ORDER_UPDATED: &str = "order[chapter_updated_at]";
const ORDER_CREATED: &str = "order[created_at]";

/// The content ratings the site's own home page lists by default. Search applies no default.
fn home_ratings() -> Vec<(&'static str, String)> {
    vec![
        ("content_ratings[]", "safe".to_string()),
        ("content_ratings[]", "suggestive".to_string()),
    ]
}

/// One page of `/titles`, highest `order` key first, with any extra filters first.
fn titles_call(order: &str, page: i32, limit: i32, filters: &[(&str, String)]) -> Call {
    let mut params: Vec<(&str, String)> = filters.to_vec();
    params.push((order, "desc".to_string()));
    params.push(("page", page.to_string()));
    params.push(("limit", limit.to_string()));
    Call::new("/titles", &params)
}

/// The trending titles over the last `days` days. The endpoint has no paging.
fn top_titles_call(days: i32, limit: i32) -> Call {
    let mut params = home_ratings();
    params.push(("type", "trending".to_string()));
    params.push(("days", days.to_string()));
    params.push(("limit", limit.to_string()));
    Call::new("/titles/top", &params)
}

/// One page of the site's hot updates.
fn hot_updates_call(page: i32) -> Call {
    let mut params = home_ratings();
    params.push(("sort", "hot".to_string()));
    params.push(("page", page.to_string()));
    params.push(("limit", PAGE_LIMIT.to_string()));
    Call::new("/titles", &params)
}

fn manga_from_api(item: ApiManga) -> Manga {
    let key = item.key();
    let url = match item.slug.as_deref().filter(|slug| !slug.is_empty()) {
        Some(slug) => format!("{BASE_URL}/title/{key}-{slug}"),
        None => format!("{BASE_URL}/title/{key}"),
    };
    Manga {
        key,
        title: item.title,
        cover: item.poster.and_then(ApiPoster::cover),
        authors: None,
        artist: None,
        description: None,
        tags: None,
        url: Some(url),
        status: status_for(item.status.as_deref()),
        content_rating: ContentRating::Safe,
        nsfw: 0,
        viewer: viewer_for_type(item.manga_type.as_deref()),
        chapters: None,
        catalog: None,
    }
}

fn page_from_api(response: ApiResponse<ApiManga>) -> PageResult {
    PageResult {
        has_next_page: response.meta.is_some_and(|m| m.has_more),
        entries: response.data.into_iter().map(manga_from_api).collect(),
    }
}

fn viewer_for_type(manga_type: Option<&str>) -> Viewer {
    match manga_type {
        Some("manhua") | Some("manhwa") => Viewer::Webtoon,
        _ => Viewer::Rtl,
    }
}

fn status_for(status: Option<&str>) -> Status {
    match status {
        Some("releasing") => Status::Ongoing,
        Some("finished" | "completed") => Status::Completed,
        Some("on_hiatus") => Status::Hiatus,
        Some("discontinued") => Status::Cancelled,
        _ => Status::Unknown,
    }
}

/// Cleans a synopsis fragment: `<br>` and block ends become line breaks, other tags are dropped
/// and character references are decoded. Runs of blank lines collapse to one paragraph break.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find(['<', '&']) {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest.starts_with('<') {
            let Some(end) = rest.find('>') else {
                rest = "";
                break;
            };
            let name = rest[1..end]
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(name.as_str(), "br" | "p" | "div" | "li") {
                out.push('\n');
            }
            rest = &rest[end + 1..];
        } else if let Some((decoded, len)) = decode_entity(rest) {
            out.push(decoded);
            rest = &rest[len..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    let mut lines: Vec<&str> = Vec::new();
    for line in out.lines().map(str::trim) {
        if line.is_empty() && lines.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    lines.join("\n").trim().to_string()
}

/// Decodes the character reference at the start of `text`, returning it and its byte length.
fn decode_entity(text: &str) -> Option<(char, usize)> {
    let end = text.find(';').filter(|end| *end <= 10)?;
    let body = &text[1..end];
    let decoded = match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        _ => {
            let number = body.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    };
    Some((decoded, end + 1))
}

/// Maps one language's chapter page into the destination, keeping the site's order.
fn append_chapters_from_api(
    chapters: &mut Vec<Chapter>,
    hid: &str,
    lang: &str,
    items: Vec<ApiChapter>,
) {
    for item in items {
        let key = item.id.text();
        let title = item.name.filter(|n| !n.is_empty());
        chapters.push(Chapter {
            title,
            chapter: item.number.as_ref().and_then(Scalar::number),
            date_updated: item
                .created_at
                .filter(|d| d.is_finite() && d.abs() <= MAX_ABS_DATE),
            url: Some(format!("{BASE_URL}/title/{hid}/chapter/{key}")),
            lang: Some(lang.to_string()),
            ..Chapter::new(key, ContentKind::Images)
        });
    }
}

/// Reads one language's chapter pages in site order and returns their items. `first` is page 1 and
/// `batch` holds the pages after it that were already fetched, in order; pages past the batch come
/// from `fetch`. Reading stops at the first empty page or the first page that says no more follow,
/// so pages after that point are never used.
fn read_chapter_pages(
    first: ApiResponse<ApiChapter>,
    batch: Vec<Result<ApiResponse<ApiChapter>>>,
    mut fetch: impl FnMut(i32) -> Result<ApiResponse<ApiChapter>>,
) -> Result<Vec<ApiChapter>> {
    let mut batch = batch.into_iter();
    let mut items = Vec::new();
    let mut page = 1;
    let mut response = first;
    loop {
        let has_more = response.meta.as_ref().is_some_and(|m| m.has_more);
        let done = response.data.is_empty() || !has_more;
        items.extend(response.data);
        if done {
            return Ok(items);
        }
        page += 1;
        response = match batch.next() {
            Some(result) => result?,
            None => fetch(page)?,
        };
    }
}

fn chapters_call(hid: &str, lang: &str, page: i32) -> Call {
    Call::new(
        format!("/titles/{hid}/chapters"),
        &[
            ("language", lang.to_string()),
            ("order", "desc".to_string()),
            ("page", page.to_string()),
            ("limit", "200".to_string()),
            ("with_total", "1".to_string()),
        ],
    )
}

impl MangaFire {
    fn get_langs() -> Vec<String> {
        if let Ok(Some(saved)) = ito_rs::defaults::get("languages") {
            let language = match saved.as_str() {
                "es-419" => "es-la",
                "pt-BR" => "pt-br",
                other => other,
            };
            if search::LANGUAGES.iter().any(|(code, _)| *code == language) {
                return vec![language.to_string()];
            }
        }
        let preferred = env::get_preferred_languages().unwrap_or_default();
        if preferred.is_empty() {
            vec!["en".to_string()]
        } else {
            preferred
        }
    }
}

fn apply_details(manga: &mut Manga, d: ApiMangaDetails) {
    let names = |items: Option<Vec<ApiEntity>>| -> Vec<String> {
        items
            .unwrap_or_default()
            .into_iter()
            .map(ApiEntity::into_name)
            .collect()
    };
    manga.title = d.title;
    manga.cover = d.poster.and_then(ApiPoster::cover);
    manga.description = d.synopsis_html.as_deref().map(strip_tags);
    let authors = names(d.authors);
    manga.authors = (!authors.is_empty()).then_some(authors);
    let artists = names(d.artists).join(", ");
    manga.artist = (!artists.is_empty()).then_some(artists);
    let tags: Vec<String> = names(d.genres)
        .into_iter()
        .chain(names(d.themes))
        .chain(names(d.demographics))
        .collect();
    manga.tags = (!tags.is_empty()).then_some(tags);
    manga.status = status_for(d.status.as_deref());
    manga.viewer = viewer_for_type(d.manga_type.as_deref());
    manga.content_rating = match d.content_rating.as_deref() {
        Some("suggestive") => ContentRating::Suggestive,
        Some("erotica" | "pornographic") => ContentRating::Nsfw,
        _ => ContentRating::Safe,
    };
    manga.nsfw = i32::from(matches!(manga.content_rating, ContentRating::Nsfw));
    manga.url = Some(format!("{BASE_URL}/title/{}", manga.key));
}

impl MangaProvider for MangaFire {
    fn get_settings() -> Option<SettingsSchema> {
        Some(SettingsSchema {
            settings: vec![Setting::Picker {
                id: "languages".to_string(),
                name: "Content Languages".to_string(),
                summary: Some("Select languages for manga content".to_string()),
                options: search::LANGUAGES
                    .iter()
                    .map(|(code, _)| code.to_string())
                    .collect(),
                default_value: "en".to_string(),
            }],
        })
    }

    fn handle_url(url: &str) -> Result<LinkValue> {
        // Series URLs look like https://mangafire.to/title/{hid}-{slug}; the key is the hid.
        let Some(idx) = url.find("/title/") else {
            return Err(ito_rs::Error::Host("Unsupported URL".to_string()));
        };
        let rest = &url[idx + "/title/".len()..];
        let hid: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if hid.is_empty() {
            return Err(ito_rs::Error::Host("Unsupported URL".to_string()));
        }
        Ok(LinkValue::Manga(Manga {
            key: hid,
            title: String::new(),
            authors: None,
            artist: None,
            description: None,
            tags: None,
            cover: None,
            url: Some(url.to_string()),
            status: Status::Unknown,
            content_rating: ContentRating::Safe,
            nsfw: 0,
            viewer: Viewer::Default,
            chapters: None,
            catalog: None,
        }))
    }

    fn get_home() -> Result<HomeLayout> {
        api::begin_invocation();
        home::home(HomeFeatures::NONE)
    }

    fn get_home_with(features: HomeFeatures) -> Result<HomeLayout> {
        api::begin_invocation();
        home::home(features)
    }

    fn get_search_capabilities() -> Result<ito_rs::controls::SearchCapabilities> {
        api::begin_invocation();
        search::capabilities()
    }

    fn get_settings_form() -> Result<ito_rs::controls::SettingsForm> {
        Ok(search::settings())
    }

    fn get_manga_list(listing: Listing, page: i32) -> Result<PageResult> {
        api::begin_invocation();
        let page = page.max(1);
        if let Some(id) = listing
            .id
            .strip_prefix("genre:")
            .filter(|id| path_code(id).is_ok())
        {
            let call = titles_call(
                ORDER_UPDATED,
                page,
                PAGE_LIMIT,
                &[("genres_in[]", id.to_owned())],
            );
            return Ok(page_from_api(api::decode(api::fetch(call))?));
        }
        if let Some(days) = listing
            .id
            .strip_prefix("top:")
            .and_then(|days| days.parse::<i32>().ok())
            .filter(|days| TRENDING_DAYS.contains(days))
        {
            // One unpaged list: later pages are empty.
            if page > 1 {
                return Ok(PageResult {
                    entries: Vec::new(),
                    has_next_page: false,
                });
            }
            let response: ApiResponse<ApiManga> =
                api::decode(api::fetch(top_titles_call(days, TOP_TITLES_MAX)))?;
            return Ok(PageResult {
                entries: home::unique(response.data, TOP_TITLES_MAX as usize)
                    .into_iter()
                    .map(manga_from_api)
                    .collect(),
                has_next_page: false,
            });
        }
        let call = match listing.id.as_str() {
            "hot" => hot_updates_call(page),
            "new" => titles_call(ORDER_CREATED, page, PAGE_LIMIT, &home_ratings()),
            other => {
                return Err(ito_rs::Error::Host(format!(
                    "Unknown MangaFire listing: {other}"
                )));
            }
        };
        Ok(page_from_api(api::decode(api::fetch(call))?))
    }

    fn get_search_manga_list(
        query: &str,
        page: i32,
        filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        api::begin_invocation();
        let params = search::params(query, page, filters)?;
        let response: ApiResponse<ApiManga> =
            api::decode(api::fetch(Call::owned("/titles", params)))?;
        Ok(page_from_api(response))
    }

    fn get_manga_update(
        mut manga: Manga,
        needs_details: bool,
        needs_chapters: bool,
    ) -> Result<Manga> {
        api::begin_invocation();
        let hid = path_code(&manga.key)?.to_string();
        let langs = if needs_chapters {
            Self::get_langs()
        } else {
            Vec::new()
        };
        // The details and the first chapter page of every language go out together.
        let mut calls = Vec::new();
        if needs_details {
            calls.push(Call::new(format!("/titles/{hid}"), &[]));
        }
        calls.extend(langs.iter().map(|lang| chapters_call(&hid, lang, 1)));
        let mut results = api::fetch_all(&calls).into_iter();
        let mut next = || results.next().expect("one result per call");

        if needs_details {
            let details: ApiDetailsResponse = api::decode(next())?;
            apply_details(&mut manga, details.data);
        }

        if needs_chapters {
            let mut chapters = Vec::new();
            for lang in &langs {
                let first: ApiResponse<ApiChapter> = api::decode(next())?;
                let more =
                    !first.data.is_empty() && first.meta.as_ref().is_some_and(|m| m.has_more);
                // `last_page` names the last page, so the pages after page 1 go out together.
                // Without it, the pages are read one at a time.
                let batch: Vec<Result<ApiResponse<ApiChapter>>> =
                    match first.meta.as_ref().and_then(|m| m.last_page) {
                        Some(last_page) if more && last_page >= 2 => {
                            let calls: Vec<Call> = (2..=last_page)
                                .map(|page| chapters_call(&hid, lang, page))
                                .collect();
                            api::fetch_all(&calls)
                                .into_iter()
                                .map(api::decode)
                                .collect()
                        }
                        _ => Vec::new(),
                    };
                let items = read_chapter_pages(first, batch, |page| {
                    api::decode(api::fetch(chapters_call(&hid, lang, page)))
                })?;
                append_chapters_from_api(&mut chapters, &hid, lang, items);
            }
            manga.chapters = Some(chapters);
        }

        Ok(manga)
    }

    fn get_page_list(_manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
        api::begin_invocation();
        let code = path_code(&chapter.key)?;
        let response: ApiPagesResponse = api::get(&format!("/chapters/{code}"), &[])?;
        Ok(response
            .data
            .pages
            .into_pages()
            .into_iter()
            .enumerate()
            .map(|(i, page)| Page {
                index: i as i32,
                content: PageContent::Url(page.url),
                has_description: false,
                description: None,
                headers: Some(HashMap::from([(
                    "Referer".to_string(),
                    format!("{BASE_URL}/"),
                )])),
            })
            .collect())
    }
}

export_manga_plugin!(MangaFire);

#[cfg(test)]
mod tests {
    use super::{ApiChapter, ApiResponse, append_chapters_from_api, read_chapter_pages};

    // A chapter list page in the shape the site's API documents: short alphanumeric ids, unix
    // seconds, and paging in `meta`. Titles and ids are made up.
    const CHAPTERS_V2: &str = r#"{"data":[{"id":"nxxwddr","number":3,"name":"","created_at":1783487239,"type":"official"},{"id":"k29fa1","number":"1.1","name":"Prologue","created_at":1783487239,"type":"official"},{"id":"b7q0zzz","number":0,"name":"Prologue","created_at":1783487239}],"meta":{"last_page":1,"has_more":false}}"#;

    #[test]
    fn chapter_keys_are_the_site_codes_in_site_order() {
        let response: ApiResponse<ApiChapter> =
            serde_json::from_str(CHAPTERS_V2).expect("chapter page parses");
        let mut chapters = Vec::new();
        append_chapters_from_api(&mut chapters, "pwpz9", "en", response.data);
        let keys: Vec<&str> = chapters.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["nxxwddr", "k29fa1", "b7q0zzz"]);
        // Numbers arrive as numbers or as text.
        assert_eq!(chapters[0].chapter, Some(3.0));
        assert_eq!(chapters[1].chapter, Some(1.1));
        assert_eq!(chapters[0].title, None);
        assert_eq!(chapters[1].title.as_deref(), Some("Prologue"));
        assert_eq!(
            chapters[0].url.as_deref(),
            Some("https://mangafire.to/title/pwpz9/chapter/nxxwddr")
        );
        ito_rs::catalog::validate_chapters(&chapters).unwrap();
    }

    #[test]
    fn saved_v1_chapter_pages_still_map() {
        let response: ApiResponse<ApiChapter> =
            serde_json::from_str(include_str!("../fixtures/chapters.json")).unwrap();
        let mut chapters = Vec::new();
        append_chapters_from_api(&mut chapters, "gl3", "en", response.data);
        assert_eq!(chapters[0].key, "156");
        assert_eq!(chapters[0].date_updated, Some(1670427637.0));
        assert_eq!(chapters[0].title.as_deref(), Some("Love & Clover"));
        assert_eq!(chapters[0].chapter, Some(60.0));
        ito_rs::catalog::validate_chapters(&chapters).unwrap();
    }

    #[test]
    fn list_rows_use_the_series_code_and_slug() {
        let page: ApiResponse<super::ApiManga> = serde_json::from_str(
            r#"{"data":[{"id":"pwpz9","slug":"sample-series","title":"Sample Series","type":"manhwa","status":"releasing","poster":{"small":"https://img.example/s.webp","large":"https://img.example/l.webp"},"year":2020,"latest_chapter":12.5,"chapter_updated_at":"2h ago"},{"id":4,"title":"Numeric id","poster":"https://img.example/p.webp"}],"meta":{"has_more":true}}"#,
        )
        .unwrap();
        assert_eq!(page.data[0].latest(), Some(12.5));
        assert_eq!(page.data[0].updated_caption().as_deref(), Some("2h ago"));
        let result = super::page_from_api(page);
        assert!(result.has_next_page);
        assert_eq!(result.entries[0].key, "pwpz9");
        assert_eq!(
            result.entries[0].url.as_deref(),
            Some("https://mangafire.to/title/pwpz9-sample-series")
        );
        assert_eq!(
            result.entries[0].cover.as_deref(),
            Some("https://img.example/l.webp")
        );
        assert!(matches!(result.entries[0].viewer, super::Viewer::Webtoon));
        assert_eq!(result.entries[1].key, "4");
        assert_eq!(
            result.entries[1].cover.as_deref(),
            Some("https://img.example/p.webp")
        );
    }

    #[test]
    fn v2_details_map_names_rating_and_rating_class() {
        let details: super::ApiDetailsResponse = serde_json::from_str(
            r#"{"data":{"id":"pwpz9","slug":"s","title":"Sample","type":"manga","status":"finished","content_rating":"erotica","poster":{"large":"https://img.example/l.webp"},"synopsis_html":"One<br>Two","authors":[{"id":1,"name":"A. Writer"}],"artists":[{"id":2,"name":"B. Drawer"},{"id":3,"name":"C. Inker"}],"genres":[{"id":1,"name":"Action"}],"themes":[{"id":2,"name":"Gore"}],"demographics":[{"id":3,"name":"Seinen"}],"year":2001,"rating":{"average":8.25,"count":10}}}"#,
        )
        .unwrap();
        let rating = details
            .data
            .rating
            .as_ref()
            .and_then(super::ApiRating::average);
        assert_eq!(rating, Some(8.25));
        let mut manga = super::manga_from_api(super::ApiManga {
            hid: Some("pwpz9".into()),
            id: None,
            slug: None,
            title: "Sample".into(),
            poster: None,
            manga_type: None,
            status: None,
            year: None,
            latest_chapter: None,
            chapter_updated_at: None,
        });
        super::apply_details(&mut manga, details.data);
        assert!(matches!(manga.status, super::Status::Completed));
        assert!(matches!(manga.content_rating, super::ContentRating::Nsfw));
        assert_eq!(
            manga.authors.as_deref(),
            Some(&["A. Writer".to_string()][..])
        );
        assert_eq!(manga.artist.as_deref(), Some("B. Drawer, C. Inker"));
        assert_eq!(
            manga.tags.as_deref(),
            Some(
                &[
                    "Action".to_string(),
                    "Gore".to_string(),
                    "Seinen".to_string()
                ][..]
            )
        );
        assert_eq!(manga.description.as_deref(), Some("One\nTwo"));
    }

    #[test]
    fn live_details_preserve_artist_status_and_content_rating() {
        let details: super::ApiDetailsResponse =
            serde_json::from_str(include_str!("../fixtures/details.json")).unwrap();
        let entries: super::ApiResponse<super::ApiManga> =
            serde_json::from_str(include_str!("../fixtures/top.json")).unwrap();
        let mut manga = super::manga_from_api(entries.data.into_iter().next().unwrap());
        super::apply_details(&mut manga, details.data);
        assert!(matches!(manga.status, super::Status::Completed));
        assert!(matches!(manga.content_rating, super::ContentRating::Nsfw));
        assert_eq!(manga.artist.as_deref(), Some("D.P"));
        assert_eq!(manga.authors.as_ref().unwrap(), &["Yamaguchi Mikoto"]);
        assert!(
            manga
                .tags
                .as_ref()
                .unwrap()
                .iter()
                .any(|tag| tag == "Shounen")
        );
        assert!(
            manga
                .cover
                .as_ref()
                .unwrap()
                .ends_with("b766c9c58fa29e4c7d1697cbe4377f45.webp")
        );
    }

    #[test]
    fn reader_pages_accept_wrapped_and_bare_lists() {
        let wrapped: super::ApiPagesResponse = serde_json::from_str(
            r#"{"data":{"language":"en","pages":{"items":[{"url":"https://img.example/1.webp"},{"url":"https://img.example/2.webp"}]}}}"#,
        )
        .unwrap();
        assert_eq!(wrapped.data.pages.into_pages().len(), 2);
        let bare: super::ApiPagesResponse =
            serde_json::from_str(r#"{"data":{"pages":[{"url":"https://img.example/1.webp"}]}}"#)
                .unwrap();
        assert_eq!(bare.data.pages.into_pages().len(), 1);
    }

    #[test]
    fn only_plain_codes_reach_request_paths() {
        assert!(super::path_code("pwpz9").is_ok());
        assert!(super::path_code("").is_err());
        assert!(super::path_code("../chapters").is_err());
        assert!(super::path_code("a?b=1").is_err());
    }

    #[test]
    fn synopsis_keeps_paragraphs_and_decodes_entities() {
        // Saved from the One Piece details response: entities and `<br>` pairs.
        let html = "is set to be executed by the &quot;Pirate King,&quot; &amp; more.  <br>\n  <br>\nTwenty-two years later <b>Luffy</b> &#8217;s &lt;tale&gt; AT&T";
        assert_eq!(
            super::strip_tags(html),
            "is set to be executed by the \"Pirate King,\" & more.\n\nTwenty-two years later Luffy \u{2019}s <tale> AT&T"
        );
        assert_eq!(super::strip_tags("<p>One</p><p>Two"), "One\n\nTwo");
    }

    fn page(json: &str) -> ApiResponse<ApiChapter> {
        serde_json::from_str(json).expect("chapter page parses")
    }

    fn ids(chapters: &[ApiChapter]) -> Vec<String> {
        chapters.iter().map(|c| c.id.text()).collect()
    }

    #[test]
    fn chapter_pages_stop_at_the_last_page_and_ignore_later_batch_results() {
        let first =
            page(r#"{"data":[{"id":"a","number":3}],"meta":{"has_more":true,"last_page":3}}"#);
        let batch = vec![
            Ok(page(
                r#"{"data":[{"id":"b","number":2}],"meta":{"has_more":false,"last_page":3}}"#,
            )),
            Err(ito_rs::Error::Host("page 3 was never needed".into())),
        ];
        let items = read_chapter_pages(first, batch, |_| {
            Err(ito_rs::Error::Host("page past the end was fetched".into()))
        })
        .expect("pages read");
        assert_eq!(ids(&items), ["a", "b"]);
    }

    #[test]
    fn chapter_pages_past_the_batch_are_fetched_one_at_a_time() {
        let first = page(r#"{"data":[{"id":"a","number":3}],"meta":{"has_more":true}}"#);
        let batch = vec![Ok(page(
            r#"{"data":[{"id":"b","number":2}],"meta":{"has_more":true}}"#,
        ))];
        let mut fetched = Vec::new();
        let items = read_chapter_pages(first, batch, |n| {
            fetched.push(n);
            Ok(page(
                r#"{"data":[{"id":"c","number":1}],"meta":{"has_more":false}}"#,
            ))
        })
        .expect("pages read");
        assert_eq!(fetched, [3]);
        assert_eq!(ids(&items), ["a", "b", "c"]);
    }

    #[test]
    fn a_failed_batch_page_fails_the_read_when_it_is_reached() {
        let first =
            page(r#"{"data":[{"id":"a","number":3}],"meta":{"has_more":true,"last_page":2}}"#);
        let batch = vec![Err(ito_rs::Error::Host("page 2 failed".into()))];
        let result = read_chapter_pages(first, batch, |_| {
            Err(ito_rs::Error::Host("unexpected fetch".into()))
        });
        assert!(result.is_err());
    }
}
