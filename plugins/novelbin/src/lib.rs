//! NovelBin's public novel catalog, chapter index, and text reader.

mod home;
mod search;

use ito_rs::controls::SearchCapabilities;
use ito_rs::models::featured::HomeFeatures;
use ito_rs::models::novel::{ContentRating, Novel, Status};
use ito_rs::models::{
    CatalogCompleteness, CatalogScope, Chapter, ChapterCatalog, ContentKind, FilterItem,
    HomeLayout, LinkValue, Listing, MediaEntry, MediaKind, MediaPageResult, Page, PageContent,
    PluginImageRequest,
};
use ito_rs::net::Request;
use ito_rs::provider::SourceProvider;
use ito_rs::{Error, Result};
use scraper::{ElementRef, Html};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;

const SITE: &str = "https://novelbin.xyz";
const CDN: &str = "https://boxnovela.b-cdn.net";
/// Local search batch size; remote paged listings use their own one-based page files.
const PAGE_SIZE: usize = 24;

pub struct NovelBin;

fn host_error() -> Error {
    Error::Host("NovelBin returned data the plugin does not understand".into())
}

fn decode_json(status: i32, body: &[u8]) -> Result<Value> {
    match status {
        200..=299 => serde_json::from_slice(body).map_err(|_| host_error()),
        // The plugin declares no settings, so an auth refusal must send the user to the website.
        _ if (400..500).contains(&status) && is_challenge(body) => Err(Error::NeedsLogin(
            "Open NovelBin in the source browser to complete site verification".into(),
        )),
        401 => Err(Error::NeedsLogin(
            "Sign in to NovelBin in the source browser".into(),
        )),
        403 => Err(Error::Server("NovelBin denied this request".into())),
        404 => Err(Error::NotFound(
            "NovelBin could not find that catalog entry".into(),
        )),
        status => Err(Error::Server(format!("NovelBin returned HTTP {status}"))),
    }
}

/// Recognises challenge pages from their markers only; the body is never logged or returned.
fn is_challenge(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    text.contains("cf-chl-")
        || text.contains("<title>Just a moment")
        || text.contains("<title>Attention Required!")
}

/// The site's own catalog requests are cross-origin fetches, so the CDN expects their Origin.
fn catalog_request(path: &str) -> Request {
    let mut request = Request::get(format!("{CDN}/{path}"));
    request.header("Referer", &format!("{SITE}/"));
    request.header("Origin", SITE);
    request
}

fn get_json(path: &str) -> Result<Value> {
    let response = catalog_request(path).send()?;
    decode_json(response.status, &response.body)
}

fn get_list(path: &str) -> Result<Value> {
    with_legacy_list(path, get_json(path))
}

/// The site's own pages fall back from the `web_` list files to the plain ones when a `web_` file
/// is missing.
fn with_legacy_list(path: &str, result: Result<Value>) -> Result<Value> {
    match result {
        Err(Error::NotFound(_)) if path.starts_with("lists/web_") => {
            get_json(&path.replacen("lists/web_", "lists/", 1))
        }
        other => other,
    }
}

/// Fetches several catalog files at once, in the order of `paths`. Requests go out together, so
/// each group of four costs one round trip, and a failed file never hides the others.
fn get_json_all(paths: &[String]) -> Vec<Result<Value>> {
    let requests: Vec<Request> = paths.iter().map(|path| catalog_request(path)).collect();
    Request::send_all(&requests)
        .into_iter()
        .map(|response| response.and_then(|response| decode_json(response.status, &response.body)))
        .collect()
}

fn safe_segment(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then_some(value)
}

/// A catalog key: the site's ASCII slug, or the percent-encoded UTF-8 the site itself uses in
/// slugs for titles with non-ASCII characters. Only unreserved ASCII and `%XX` escapes of bytes
/// from 0x80 up that decode as UTF-8 are accepted, so no separator, dot segment or reserved
/// character can reach a path. Escape digits are canonicalised to lowercase, so `%E2%9C%95` and
/// `%e2%9c%95` name the same key.
fn catalog_key(value: &str) -> Option<Cow<'_, str>> {
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return safe_segment(value).map(Cow::Borrowed);
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut canonical = String::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let high_digit = *bytes.get(index + 1)?;
            let low_digit = *bytes.get(index + 2)?;
            let high = hex_value(high_digit)?;
            let low = hex_value(low_digit)?;
            let escaped = high << 4 | low;
            if escaped < 0x80 {
                return None;
            }
            decoded.push(escaped);
            canonical.push('%');
            canonical.push(char::from(high_digit.to_ascii_lowercase()));
            canonical.push(char::from(low_digit.to_ascii_lowercase()));
            index += 3;
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
            decoded.push(byte);
            canonical.push(char::from(byte));
            index += 1;
        } else {
            return None;
        }
    }
    std::str::from_utf8(&decoded).ok()?;
    Some(if canonical == value {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(canonical)
    })
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

fn string(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

fn array(value: &Value) -> Option<&[Value]> {
    value.as_array().map(Vec::as_slice).or_else(|| {
        value
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
    })
}

fn image_url(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let normalized = raw.replace("https://api.boxnovela.com/", "https://boxnovela.b-cdn.net/");
    if normalized.starts_with("https://boxnovela.b-cdn.net/") {
        Some(normalized)
    } else if let Some(path) = normalized.strip_prefix("/thumbnail/") {
        Some(format!("{CDN}/thumbnail/{path}"))
    } else if let Some(path) = normalized.strip_prefix("thumbnail/") {
        Some(format!("{CDN}/thumbnail/{path}"))
    } else if normalized.starts_with('/') && !normalized.starts_with("//") {
        Some(format!("{SITE}{normalized}"))
    } else {
        None
    }
}

fn image_origin(url: &str) -> Option<&'static str> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if path.is_empty() || host.contains('@') || host.contains(':') {
        return None;
    }
    match host {
        "boxnovela.b-cdn.net" => Some(CDN),
        "novelbin.xyz" => Some(SITE),
        _ => None,
    }
}

/// Genre names as the site writes them.
fn genre_names(value: &Value) -> impl Iterator<Item = &str> {
    value
        .get("genres")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn tags(value: &Value) -> Option<Vec<String>> {
    let tags: Vec<String> = genre_names(value).map(str::to_owned).collect();
    (!tags.is_empty()).then_some(tags)
}

/// Adult flags and genre labels; list-only cards lack genres and remain unrated.
fn content_rating(value: &Value) -> ContentRating {
    let flagged = ["adult", "is_adult", "nsfw", "18_plus"]
        .iter()
        .any(|key| value.get(*key).and_then(Value::as_bool) == Some(true));
    let has_tag = |tag: &str| genre_names(value).any(|name| name.eq_ignore_ascii_case(tag));
    if flagged
        || ["adult", "bdsm", "smut", "erotica", "hentai", "r18"]
            .iter()
            .any(|tag| has_tag(tag))
    {
        ContentRating::Nsfw
    } else if has_tag("mature") || has_tag("ecchi") || has_tag("sexy") {
        ContentRating::Suggestive
    } else {
        ContentRating::Safe
    }
}

fn status(value: Option<&str>) -> Status {
    match value.unwrap_or_default().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "finished" => Status::Completed,
        "hiatus" | "on hiatus" => Status::Hiatus,
        "cancelled" | "canceled" => Status::Cancelled,
        "ongoing" | "updating" | "in progress" => Status::Ongoing,
        _ => Status::Unknown,
    }
}

fn novel_from(value: &Value, slug: &str) -> Novel {
    let title = string(value, "title").unwrap_or_else(|| slug.replace('-', " "));
    let author = string(value, "author").filter(|author| !author.trim().is_empty());
    let authors = author.map(|author| vec![author]);
    let rating = content_rating(value);
    Novel {
        key: slug.to_owned(),
        title,
        authors,
        artist: None,
        description: string(value, "description")
            .and_then(|description| clean_description(&description)),
        tags: tags(value),
        cover: image_url(string(value, "cover").or_else(|| string(value, "image"))),
        url: Some(format!("{SITE}/novel/{slug}")),
        status: status(string(value, "status").as_deref()),
        nsfw: i32::from(matches!(rating, ContentRating::Nsfw)),
        content_rating: rating,
        chapters: None,
        catalog: None,
    }
}

/// The novel a catalog row describes; its slug must be a usable catalog key.
fn novel_from_row(row: &Value) -> Result<Novel> {
    let slug = string(row, "slug").ok_or_else(host_error)?;
    let slug = catalog_key(&slug).ok_or_else(host_error)?;
    Ok(novel_from(row, &slug))
}

fn entry_from_item(item: &Value) -> Result<MediaEntry> {
    novel_from_row(item).map(MediaEntry::Novel)
}

/// How a catalog response is paged; decided by the listing path, never by the JSON shape.
#[derive(Clone, Copy)]
enum Paging {
    /// One page file per request; the site reports `has_more`.
    Remote,
    /// The response is the whole catalog, sliced into `PAGE_SIZE` batches here.
    Local,
}

fn page_result(data: &Value, page: i32, paging: Paging) -> Result<MediaPageResult> {
    let items = array(data).ok_or_else(host_error)?;
    require_usable_rows(items)?;
    match paging {
        Paging::Remote => {
            let entries = items
                .iter()
                .filter(|row| has_catalog_slug(row))
                .map(entry_from_item)
                .collect::<Result<Vec<_>>>()?;
            let has_next_page = data
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(MediaPageResult {
                entries,
                has_next_page,
            })
        }
        Paging::Local => index_page(items.iter(), page),
    }
}

/// A listing that has rows but no row with a usable slug has changed shape. That is an error, not
/// an empty page.
fn require_usable_rows(items: &[Value]) -> Result<()> {
    if !items.is_empty() && !items.iter().any(has_catalog_slug) {
        return Err(host_error());
    }
    Ok(())
}

/// One `PAGE_SIZE` batch of a catalog listing. Rows whose slug cannot form an entry are skipped,
/// and only the rows of the requested batch are converted.
fn index_page<'a>(rows: impl Iterator<Item = &'a Value>, page: i32) -> Result<MediaPageResult> {
    let offset = (page.max(1) as usize - 1).saturating_mul(PAGE_SIZE);
    let mut usable = rows.filter(|row| has_catalog_slug(row));
    let entries = usable
        .by_ref()
        .skip(offset)
        .take(PAGE_SIZE)
        .map(entry_from_item)
        .collect::<Result<Vec<_>>>()?;
    let has_next_page = usable.next().is_some();
    Ok(MediaPageResult {
        entries,
        has_next_page,
    })
}

fn has_catalog_slug(row: &Value) -> bool {
    row.get("slug")
        .and_then(Value::as_str)
        .and_then(catalog_key)
        .is_some()
}

fn listing_path(listing: &Listing, page: i32) -> Result<(String, Paging)> {
    let page = page.max(1);
    match listing.id.as_str() {
        "popular" => Ok(("lists/web_popular.json".into(), Paging::Local)),
        "latest" => Ok((format!("lists/web_latest_{page}.json"), Paging::Remote)),
        id if id.starts_with("genre:") => {
            let slug = id.strip_prefix("genre:").unwrap_or_default();
            safe_segment(slug)
                .map(|slug| {
                    (
                        format!("lists/web_genre_{slug}_{page}.json"),
                        Paging::Remote,
                    )
                })
                .ok_or_else(|| Error::NotFound("Unknown NovelBin genre".into()))
        }
        id if id.starts_with("status:") => {
            let slug = id.strip_prefix("status:").unwrap_or_default();
            safe_segment(slug)
                .map(|slug| {
                    (
                        format!("lists/web_status_{slug}_{page}.json"),
                        Paging::Remote,
                    )
                })
                .ok_or_else(|| Error::NotFound("Unknown NovelBin status".into()))
        }
        _ => Err(Error::NotFound("Unknown NovelBin listing".into())),
    }
}

fn page_at(index: usize, content: PageContent) -> Page {
    Page {
        index: index as i32,
        content,
        has_description: false,
        description: None,
        headers: None,
    }
}

/// Plain-text description: paragraphs are kept apart by a blank line, line breaks are kept.
fn clean_description(raw: &str) -> Option<String> {
    let paragraphs = extract_reader_content(raw)
        .ok()?
        .into_iter()
        .filter_map(|content| match content {
            PageContent::Text(text) => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>();
    (!paragraphs.is_empty()).then(|| paragraphs.join("\n\n"))
}

/// Reads the chapter rows into chapters. The row id is the reader's chapter number and does not
/// shift when chapters are inserted. The reading order is `tocIndex` when every row carries it,
/// otherwise `index` when every row carries it, otherwise the file's own order.
fn parse_chapters(slug: &str, novel_id: &str, items: &[Value]) -> Result<Vec<Chapter>> {
    let order_key = ["tocIndex", "index"].into_iter().find(|key| {
        items
            .iter()
            .all(|item| item.get(*key).and_then(Value::as_i64).is_some())
    });
    items
        .iter()
        .enumerate()
        .map(|(position, item)| {
            let id = item
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(host_error)?;
            let title = string(item, "title");
            let number = title.as_deref().and_then(chapter_number);
            let order = order_key
                .and_then(|key| item.get(key).and_then(Value::as_i64))
                .or_else(|| i64::try_from(position).ok());
            Ok(Chapter {
                title,
                chapter: number,
                url: Some(format!("{SITE}/read/{slug}/chapter-{}", id + 1)),
                lang: Some("en".into()),
                reading_order: order,
                ..Chapter::new(format!("{novel_id}:{id}"), ContentKind::Text)
            })
        })
        .collect()
}

/// The chapter rows of a novel: the numeric-id file the site reads, or the slug file when the id
/// file did not load.
fn chapter_list(by_id: Result<Value>, by_slug: Result<Value>) -> Result<Value> {
    match (by_id, by_slug) {
        (Ok(rows), _) if rows.is_array() => Ok(rows),
        (_, Ok(rows)) if rows.is_array() => Ok(rows),
        (Err(error), _) => Err(error),
        _ => Err(host_error()),
    }
}

/// The site lists every chapter of a novel in one file and states how many it has.
fn chapter_catalog(declared: Option<u64>, listed: usize) -> ChapterCatalog {
    let listed = listed as u64;
    let completeness = match declared {
        Some(total) if total == listed => CatalogCompleteness::Complete,
        Some(total) if total > listed => CatalogCompleteness::Partial,
        _ => CatalogCompleteness::Unknown,
    };
    ChapterCatalog {
        scope: CatalogScope::Visible,
        completeness,
    }
}

/// Splits `Chapter 12: Title` into the chapter number and the title that follows it.
fn split_chapter_title(title: &str) -> Option<(f64, &str)> {
    let title = title.trim();
    let word = title.get(..7)?;
    if !word.eq_ignore_ascii_case("chapter") {
        return None;
    }
    let rest = &title[7..];
    // The site separates the word and number with a regular or a non-breaking space.
    let normalized = rest.trim_start();
    if normalized.len() == rest.len() {
        return None;
    }
    let end = normalized
        .find(|character: char| !character.is_ascii_digit() && character != '.')
        .unwrap_or(normalized.len());
    let number = normalized[..end].trim_end_matches('.').parse().ok()?;
    let name = normalized[end..]
        .trim_start_matches(|character: char| {
            character.is_whitespace()
                || matches!(character, ':' | '.' | '-' | '\u{2013}' | '\u{2014}')
        })
        .trim_end();
    Some((number, name))
}

fn chapter_number(title: &str) -> Option<f64> {
    split_chapter_title(title).map(|(number, _)| number)
}

fn readable_chapter_path(chapter: &Chapter) -> Result<String> {
    let (novel_id, id) = chapter.key.split_once(':').ok_or_else(host_error)?;
    let novel_id = catalog_key(novel_id).ok_or_else(host_error)?;
    let id: u64 = id.parse().map_err(|_| host_error())?;
    Ok(format!("read/{novel_id}/{id}.json"))
}

fn chapter_pages(chapter: &Chapter) -> Result<Vec<Page>> {
    let data = get_json(&readable_chapter_path(chapter)?)?;
    let html = string(&data, "content").ok_or_else(host_error)?;
    let contents = extract_reader_content(&html)?;
    if contents.is_empty() {
        return Err(Error::NotFound(
            "NovelBin returned no readable chapter content".into(),
        ));
    }
    Ok(contents
        .into_iter()
        .enumerate()
        .map(|(index, content)| page_at(index, content))
        .collect())
}

/// Elements whose text is never story prose. Class-based ad rules were removed because no
/// observed reader payload carries ad or promo markup.
fn non_story_element(element: ElementRef<'_>) -> bool {
    matches!(
        element.value().name(),
        "script" | "style" | "noscript" | "iframe" | "nav"
    )
}

fn finish_paragraph(text: &mut String, contents: &mut Vec<PageContent>) {
    let start = text.len() - text.trim_start().len();
    let end = text.trim_end().len();
    if start >= end {
        text.clear();
        return;
    }
    text.truncate(end);
    if start > 0 {
        text.drain(..start);
    }
    contents.push(PageContent::Text(std::mem::take(text)));
}

fn extract_reader_content(html: &str) -> Result<Vec<PageContent>> {
    let document = Html::parse_fragment(html);
    let mut contents = Vec::new();
    let mut text = String::new();
    let mut block = None;
    for node in document.root_element().descendants() {
        if ElementRef::wrap(node).is_some_and(non_story_element)
            || node
                .ancestors()
                .filter_map(ElementRef::wrap)
                .any(non_story_element)
        {
            continue;
        }
        if let Some(value) = node.value().as_text() {
            let parent_block = node
                .ancestors()
                .find(|parent| {
                    parent.value().as_element().is_some_and(|element| {
                        matches!(
                            element.name(),
                            "p" | "div" | "section" | "blockquote" | "li" | "h1" | "h2" | "h3"
                        )
                    })
                })
                .map(|parent| parent.id());
            if parent_block != block {
                finish_paragraph(&mut text, &mut contents);
                block = parent_block;
            }
            text.push_str(value);
        } else if let Some(element) = node.value().as_element() {
            match element.name() {
                "br" => text.push('\n'),
                "img" => {
                    if let Some(url) = element
                        .attr("src")
                        .or_else(|| element.attr("data-src"))
                        .or_else(|| element.attr("data-original"))
                        .and_then(|url| image_url(Some(url.to_owned())))
                    {
                        finish_paragraph(&mut text, &mut contents);
                        contents.push(PageContent::Url(url));
                    }
                }
                _ => {}
            }
        }
    }
    finish_paragraph(&mut text, &mut contents);
    Ok(contents)
}

fn parse_link(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    if !matches!(
        host.to_ascii_lowercase().as_str(),
        "novelbin.xyz"
            | "www.novelbin.xyz"
            | "novelbin.me"
            | "www.novelbin.me"
            | "novelbin.com"
            | "www.novelbin.com"
            | "novelbin.org"
            | "www.novelbin.org"
    ) {
        return None;
    }
    let mut segments = path.split(['?', '#']).next()?.split('/');
    match segments.next()? {
        "novel" | "read" => catalog_key(segments.next()?).map(Cow::into_owned),
        _ => None,
    }
}

impl SourceProvider for NovelBin {
    const KINDS: &'static [MediaKind] = &[MediaKind::Novel];

    fn get_home() -> Result<HomeLayout> {
        home::home(HomeFeatures::NONE)
    }

    fn get_home_with(features: HomeFeatures) -> Result<HomeLayout> {
        home::home(features)
    }

    fn get_search_capabilities(_kind: Option<MediaKind>) -> Result<SearchCapabilities> {
        Ok(search::capabilities())
    }

    fn get_listing(listing: Listing, page: i32) -> Result<MediaPageResult> {
        let (path, paging) = listing_path(&listing, page)?;
        page_result(&get_list(&path)?, page, paging)
    }

    fn search(
        query: &str,
        page: i32,
        _kind: Option<MediaKind>,
        filters: Vec<FilterItem>,
    ) -> Result<MediaPageResult> {
        search::search(query, page, &filters)
    }

    fn get_media_update(
        mut entry: MediaEntry,
        needs_details: bool,
        needs_units: bool,
    ) -> Result<MediaEntry> {
        let MediaEntry::Novel(novel) = &mut entry else {
            return Err(Error::Unsupported);
        };
        if !needs_details && !needs_units {
            return Ok(entry);
        }
        let slug = catalog_key(&novel.key).ok_or_else(host_error)?;
        let details = get_json(&format!("novel/{slug}.json"))?;
        novel.title = string(&details, "title").unwrap_or_else(|| novel.title.clone());
        novel.authors = string(&details, "author").map(|author| vec![author]);
        novel.description =
            string(&details, "description").and_then(|description| clean_description(&description));
        novel.tags = tags(&details);
        novel.cover = image_url(string(&details, "cover").or_else(|| string(&details, "image")))
            .or(novel.cover.take());
        novel.status = status(string(&details, "status").as_deref());
        novel.content_rating = content_rating(&details);
        novel.nsfw = i32::from(matches!(novel.content_rating, ContentRating::Nsfw));
        novel.url = Some(format!("{SITE}/novel/{slug}"));
        if needs_units {
            let novel_id = details
                .get("id")
                .map(|id| {
                    id.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| id.to_string())
                })
                .unwrap_or_else(|| slug.to_string());
            let novel_id = catalog_key(&novel_id).ok_or_else(host_error)?;
            // The numeric-id file is the site's chapter list; the slug file is read only when it
            // fails, so the usual load stays at two requests.
            let rows = match get_json(&format!("chapters/{novel_id}.json")) {
                Ok(rows) if rows.is_array() => rows,
                by_id => chapter_list(by_id, get_json(&format!("chapters/{slug}.json")))?,
            };
            let rows = rows.as_array().ok_or_else(host_error)?;
            let chapters = parse_chapters(&slug, &novel_id, rows)?;
            novel.catalog = Some(chapter_catalog(
                details.get("total_chapters").and_then(Value::as_u64),
                chapters.len(),
            ));
            novel.chapters = Some(chapters);
        }
        Ok(entry)
    }

    fn get_chapter_pages(entry: MediaEntry, chapter: Chapter) -> Result<Vec<Page>> {
        if !matches!(entry, MediaEntry::Novel(_)) {
            return Err(Error::Unsupported);
        }
        chapter_pages(&chapter)
    }

    fn handle_url(url: &str) -> Result<LinkValue> {
        let slug = parse_link(url).ok_or(Error::Unsupported)?;
        let data = get_json(&format!("novel/{slug}.json"))?;
        Ok(LinkValue::Novel(novel_from(&data, &slug)))
    }

    fn get_image_origins() -> Result<Vec<String>> {
        Ok(vec![CDN.into(), SITE.into()])
    }
    fn get_image_request(url: &str) -> Result<PluginImageRequest> {
        if image_origin(url).is_none() {
            return Err(Error::Unsupported);
        }
        Ok(PluginImageRequest {
            url: url.to_owned(),
            headers: Some(HashMap::from([("Referer".into(), format!("{SITE}/"))])),
        })
    }
}

ito_rs::export_plugin!(NovelBin);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::search_page;

    #[test]
    fn canonical_and_historical_series_links_keep_slug_identity() {
        for url in [
            "https://novelbin.xyz/novel/quiet-sample",
            "https://novelbin.me/read/quiet-sample/chapter-1",
            "http://www.novelbin.com/novel/quiet-sample",
        ] {
            assert_eq!(
                parse_link(url).as_deref(),
                Some("quiet-sample"),
                "input {url}"
            );
        }
        assert_eq!(parse_link("https://example.org/novel/quiet-sample"), None);
        assert_eq!(parse_link("https://novelbin.xyz/novel/../private"), None);
    }

    #[test]
    fn remote_paged_listings_return_every_item_and_follow_has_more() {
        let mut items = (0..25).map(|index| serde_json::json!({"id":format!("item-{index}"),"slug":format!("story-{index}"),"title":format!("Story {index}")})).collect::<Vec<_>>();
        let data = serde_json::json!({"data":items,"has_more":true});
        let first = page_result(&data, 1, Paging::Remote).expect("synthetic list shape is valid");
        assert_eq!(first.entries.len(), 25);
        assert!(first.has_next_page);
        items.truncate(24);
        let final_data = serde_json::json!({"data":items,"has_more":false});
        let final_page =
            page_result(&final_data, 2, Paging::Remote).expect("synthetic list shape is valid");
        assert_eq!(final_page.entries.len(), 24);
        assert!(!final_page.has_next_page);
    }

    #[test]
    fn malformed_catalog_and_untrusted_slugs_fail_closed() {
        assert!(
            page_result(
                &serde_json::json!({"data":[{"title":"missing slug"}],"has_more":false}),
                1,
                Paging::Remote,
            )
            .is_err()
        );
        let mixed = serde_json::json!({"data":[{"title":"missing slug"},{"slug":"quiet-sample","title":"Quiet"}],"has_more":false});
        let page = page_result(&mixed, 1, Paging::Remote).expect("one usable row is enough");
        assert_eq!(page.entries.len(), 1);
        assert!(page_result(&serde_json::json!({"unexpected": []}), 1, Paging::Local).is_err());
        assert_eq!(safe_segment("../sample"), None);
        assert_eq!(safe_segment("sample/name"), None);
        assert_eq!(safe_segment("sample-name_2"), Some("sample-name_2"));
    }

    #[test]
    fn chapter_rows_are_keyed_by_row_id_and_numbered_from_titles() {
        let rows = [
            serde_json::json!({"id":0,"tocIndex":0,"title":"Chapter 0: Beginning"}),
            serde_json::json!({"id":1,"tocIndex":1,"title":"Chapter 3.5: Interlude"}),
            serde_json::json!({"id":7,"tocIndex":2,"title":"Chapter\u{a0}4: Restricted"}),
        ];
        let chapters =
            parse_chapters("quiet-sample", "91", &rows).expect("synthetic rows are valid");
        ito_rs::catalog::validate_chapters(&chapters).expect("SDK accepts the chapter list");
        assert_eq!(
            chapters
                .iter()
                .map(|chapter| chapter.key.as_str())
                .collect::<Vec<_>>(),
            ["91:0", "91:1", "91:7"]
        );
        assert_eq!(
            chapters
                .iter()
                .map(|chapter| chapter.chapter)
                .collect::<Vec<_>>(),
            [Some(0.0), Some(3.5), Some(4.0)]
        );
        assert_eq!(chapters[2].paywalled, None);
        assert_eq!(chapters[0].kind, ContentKind::Text);
        assert_eq!(
            readable_chapter_path(&chapters[2]).expect("row id is addressable"),
            "read/91/7.json"
        );
        assert!(
            parse_chapters(
                "quiet-sample",
                "91",
                &[serde_json::json!({"title":"Chapter 1"})]
            )
            .is_err()
        );
    }

    #[test]
    fn response_errors_and_invalid_json_are_distinguished_without_body_leakage() {
        assert!(matches!(
            decode_json(401, b"private fixture"),
            Err(Error::NeedsLogin(_))
        ));
        assert!(matches!(
            decode_json(403, b"challenge fixture"),
            Err(Error::Server(_))
        ));
        assert!(matches!(
            decode_json(403, b"<title>Just a moment</title>"),
            Err(Error::NeedsLogin(_))
        ));
        assert!(matches!(
            decode_json(404, b"not found fixture"),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            decode_json(503, b"server fixture"),
            Err(Error::Server(_))
        ));
        assert!(matches!(
            decode_json(200, b"<html>fixture</html>"),
            Err(Error::Host(_))
        ));
    }

    #[test]
    fn description_paragraphs_and_line_breaks_are_kept_apart() {
        assert_eq!(
            clean_description("<p>First line.</p><p>Second line.</p>").as_deref(),
            Some("First line.\n\nSecond line.")
        );
        assert_eq!(
            clean_description("<p>One<br>Two</p><script>ignored</script>").as_deref(),
            Some("One\nTwo")
        );
        assert_eq!(clean_description("<p> </p>"), None);
    }

    #[test]
    fn paragraphs_and_illustrations_keep_order_and_skip_scripts() {
        let contents = extract_reader_content(
            r#"
            <p> First paragraph. </p>
            <p><img src="https://boxnovela.b-cdn.net/image-fixture.webp"></p>
            <p>Second paragraph.</p><script>ignored script</script>
        "#,
        )
        .expect("synthetic story HTML parses");
        assert!(matches!(&contents[0], PageContent::Text(text) if text == "First paragraph."));
        assert!(
            matches!(&contents[1], PageContent::Url(url) if url.ends_with("/image-fixture.webp"))
        );
        assert!(matches!(&contents[2], PageContent::Text(text) if text == "Second paragraph."));
        assert_eq!(contents.len(), 3);
    }
    #[test]
    fn image_requests_are_limited_to_declared_origins() {
        assert_eq!(
            image_origin("https://boxnovela.b-cdn.net/covers/sample.webp"),
            Some(CDN)
        );
        assert_eq!(
            image_origin("https://novelbin.xyz/covers/sample.webp"),
            Some(SITE)
        );
        assert_eq!(
            image_origin("https://boxnovela.b-cdn.net.evil.test/image"),
            None
        );
        assert_eq!(image_origin("http://boxnovela.b-cdn.net/image"), None);
        assert_eq!(
            image_url(Some("https://api.boxnovela.com/covers/sample.webp".into())).as_deref(),
            Some("https://boxnovela.b-cdn.net/covers/sample.webp")
        );
        assert_eq!(
            image_url(Some("/thumbnail/sample.webp".into())).as_deref(),
            Some("https://boxnovela.b-cdn.net/thumbnail/sample.webp")
        );
    }

    #[test]
    fn adult_metadata_is_not_marked_safe() {
        assert!(matches!(
            content_rating(&serde_json::json!({"is_adult":true})),
            ContentRating::Nsfw
        ));
        assert!(matches!(
            content_rating(&serde_json::json!({"is_adult":false})),
            ContentRating::Safe
        ));
        // The live Naruto detail payload uses genre labels, not a boolean adult flag.
        assert!(matches!(
            content_rating(
                &serde_json::json!({"genres":["Fantasy","Adult","Harem","System","Action","Ecchi"]})
            ),
            ContentRating::Nsfw
        ));
        assert!(matches!(
            content_rating(&serde_json::json!({"genres":["Yaoi","Romance","Ecchi","Josei"]})),
            ContentRating::Suggestive
        ));
    }

    #[test]
    fn percent_encoded_catalog_keys_are_kept_as_the_site_writes_them() {
        for key in [
            "pure-love-%e2%9c%95-insult-complex",
            "%c2%bd-prince",
            "pokemon%ef%bc%9ason-of-giovanni",
            "sample-name_2",
        ] {
            assert_eq!(catalog_key(key).as_deref(), Some(key), "input {key}");
        }
        for key in [
            "",
            "%41",
            "%2e%2e",
            "%2f",
            "%ff",
            "%e2%9c",
            "%e2%9c%95/x",
            "%e2%9c%g1",
            "bad%",
            "../sample",
            "sample name",
        ] {
            assert_eq!(catalog_key(key).as_deref(), None, "input {key}");
        }
        assert_eq!(
            parse_link("https://novelbin.xyz/novel/pure-love-%e2%9c%95-insult-complex").as_deref(),
            Some("pure-love-%e2%9c%95-insult-complex")
        );
    }

    #[test]
    fn index_search_skips_rows_that_cannot_form_an_entry() {
        let mut rows: Vec<Value> = (0..25)
            .map(|index| serde_json::json!({"slug": format!("story-{index}"), "title": format!("Story {index}")}))
            .collect();
        rows.insert(
            3,
            serde_json::json!({"slug": "pure-love-%e2%9c%95-insult-complex", "title": "Pure Love x Insult Complex"}),
        );
        rows.insert(
            5,
            serde_json::json!({"slug": "bad/slug", "title": "Story bad"}),
        );
        rows.push(serde_json::json!({"title": "Story without a slug"}));
        let data = Value::Array(rows);
        let first = search_page(&data, "", 1).expect("index is a list");
        assert_eq!(first.entries.len(), PAGE_SIZE);
        assert!(first.has_next_page);
        let second = search_page(&data, "", 2).expect("index is a list");
        assert_eq!(second.entries.len(), 2);
        assert!(!second.has_next_page);
        let matched = search_page(&data, "  INSULT ", 1).expect("index is a list");
        assert!(matches!(
            matched.entries.as_slice(),
            [MediaEntry::Novel(novel)] if novel.key == "pure-love-%e2%9c%95-insult-complex"
        ));
        assert!(search_page(&serde_json::json!({"unexpected": []}), "", 1).is_err());
    }

    #[test]
    fn an_index_whose_rows_lack_slugs_is_an_error_not_an_empty_listing() {
        let rows = serde_json::json!([{"title": "Story one"}, {"title": "Story two"}]);
        assert!(page_result(&rows, 1, Paging::Local).is_err());
        assert!(
            page_result(
                &serde_json::json!({"data": rows.clone(), "has_more": false}),
                1,
                Paging::Remote,
            )
            .is_err()
        );
        assert!(search_page(&rows, "", 1).is_err());
        assert!(search_page(&rows, "story", 1).is_err());
        let empty = serde_json::json!([]);
        let none =
            page_result(&empty, 1, Paging::Local).expect("an empty index is an empty listing");
        assert!(none.entries.is_empty());
        assert!(!none.has_next_page);
    }

    #[test]
    fn a_partial_toc_index_falls_back_to_the_files_order() {
        let rows = [
            serde_json::json!({"id": 5, "title": "Prologue"}),
            serde_json::json!({"id": 9, "tocIndex": 7, "title": "Chapter 1"}),
            serde_json::json!({"id": 2, "title": "Chapter 2"}),
        ];
        let chapters = parse_chapters("sample", "1", &rows).expect("rows are valid");
        assert_eq!(
            chapters
                .iter()
                .map(|chapter| chapter.reading_order)
                .collect::<Vec<_>>(),
            [Some(0), Some(1), Some(2)]
        );
    }

    #[test]
    fn index_orders_the_file_when_every_row_carries_it() {
        let rows = [
            serde_json::json!({"id": 5, "index": 2, "title": "Chapter 3"}),
            serde_json::json!({"id": 9, "index": 0, "title": "Prologue"}),
        ];
        let chapters = parse_chapters("sample", "1", &rows).expect("rows are valid");
        assert_eq!(
            chapters
                .iter()
                .map(|chapter| chapter.reading_order)
                .collect::<Vec<_>>(),
            [Some(2), Some(0)]
        );
    }

    #[test]
    fn toc_index_wins_over_index_when_every_row_carries_it() {
        let rows = [
            serde_json::json!({"id": 5, "tocIndex": 3, "index": 0, "title": "Chapter 3"}),
            serde_json::json!({"id": 9, "tocIndex": 1, "index": 9, "title": "Chapter 1"}),
        ];
        let chapters = parse_chapters("sample", "1", &rows).expect("rows are valid");
        assert_eq!(
            chapters
                .iter()
                .map(|chapter| chapter.reading_order)
                .collect::<Vec<_>>(),
            [Some(3), Some(1)]
        );
    }

    #[test]
    fn the_numeric_id_chapter_file_wins_over_the_slug_file() {
        let chapters = chapter_list(
            Ok(serde_json::json!([{"id": 1}])),
            Ok(serde_json::json!([{"id": 2}])),
        )
        .expect("a list");
        assert_eq!(chapters, serde_json::json!([{"id": 1}]));
    }

    #[test]
    fn the_slug_chapter_file_is_the_fallback() {
        let rows = serde_json::json!([{"id": 2}]);
        let failed_id = chapter_list(Err(host_error()), Ok(rows.clone())).expect("a list");
        assert_eq!(failed_id, rows);
        let not_a_list = chapter_list(Ok(serde_json::json!({"unexpected": []})), Ok(rows.clone()))
            .expect("a list");
        assert_eq!(not_a_list, rows);
    }

    #[test]
    fn no_chapter_list_from_either_file_is_an_error() {
        assert!(chapter_list(Err(host_error()), Err(host_error())).is_err());
        assert!(chapter_list(Ok(serde_json::json!({})), Err(host_error())).is_err());
    }

    #[test]
    fn bdsm_and_sexy_tags_are_not_safe() {
        assert!(matches!(
            content_rating(&serde_json::json!({"genres":["Hot","Romance","BDSM"]})),
            ContentRating::Nsfw
        ));
        assert!(matches!(
            content_rating(&serde_json::json!({"genres":["Dark","Sexy","Romance"]})),
            ContentRating::Suggestive
        ));
    }

    #[test]
    fn catalog_completeness_never_claims_a_truncated_list_is_complete() {
        assert_eq!(
            chapter_catalog(Some(69), 69).completeness,
            CatalogCompleteness::Complete
        );
        assert_eq!(
            chapter_catalog(Some(69), 68).completeness,
            CatalogCompleteness::Partial
        );
        assert_eq!(
            chapter_catalog(None, 69).completeness,
            CatalogCompleteness::Unknown
        );
        assert_eq!(
            chapter_catalog(Some(68), 69).completeness,
            CatalogCompleteness::Unknown
        );
    }

    #[test]
    fn percent_escape_case_does_not_change_the_key() {
        assert_eq!(
            catalog_key("pure-love-%E2%9C%95-insult-complex").as_deref(),
            Some("pure-love-%e2%9c%95-insult-complex")
        );
        assert_eq!(
            catalog_key("%C2%BD-Prince").as_deref(),
            Some("%c2%bd-Prince")
        );
        assert_eq!(
            parse_link("https://novelbin.xyz/novel/pure-love-%E2%9C%95-insult-complex"),
            parse_link("https://novelbin.xyz/novel/pure-love-%e2%9c%95-insult-complex"),
        );
    }
}
