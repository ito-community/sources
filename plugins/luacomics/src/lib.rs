use ito_rs::export_manga_plugin;
use ito_rs::provider::MangaProvider;
use ito_rs::models::{ContentKind, Listing, FilterItem, Page, PageContent, HomeLayout, LinkValue};
use ito_rs::models::manga::{Manga, Chapter, PageResult, Status, ContentRating, Viewer};
use ito_rs::net::Request;
use ito_rs::html::Node;
use ito_rs::Result;

mod models;
use models::{ApiChapter, SeriesResponse, ApiSeries};
mod home;
mod time;

const BASE_URL: &str = "https://luacomic.org";
const API_URL: &str = "https://api.luacomic.org";

/// A GET to the comic API. The API expects the site as its Referer.
fn api_request(url: String) -> Request {
    let mut request = Request::get(url);
    request.header("Referer", "https://luacomic.org/");
    request
}

struct LuaComic;

impl LuaComic {
    fn urlencode(s: &str) -> String {
        let mut encoded = String::new();
        for b in s.as_bytes() {
            match *b as char {
                'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => encoded.push(*b as char),
                ' ' => encoded.push_str("%20"),
                _ => encoded.push_str(&format!("%{:02X}", b)),
            }
        }
        encoded
    }

    fn get_clean_cover_url(encoded: String) -> String {
        if let Some(start) = encoded.find("url=") {
            let rest = &encoded[start + 4..];
            let end = rest.find('&').unwrap_or(rest.len());
            let url_part = &rest[..end];
            
            let decoded = url_part
                .replace("%3A", ":")
                .replace("%2F", "/")
                .replace("%3F", "?")
                .replace("%3D", "=")
                .replace("%26", "&")
                .replace("%20", " ")
                .replace("%2D", "-");
            
            return decoded;
        }
        encoded
    }

    fn slug_to_title(slug: &str) -> String {
        slug.replace('-', " ")
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    None => String::new(),
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                }
            })
            .collect::<Vec<String>>()
            .join(" ")
    }

    /// The site's status text as a publication status.
    fn status(text: &str) -> Status {
        match text {
            "Ongoing" => Status::Ongoing,
            "Completed" => Status::Completed,
            "Hiatus" => Status::Hiatus,
            "Dropped" => Status::Cancelled,
            _ => Status::Unknown,
        }
    }

    fn api_series_to_manga(series: ApiSeries) -> Manga {
        Manga {
            key: format!("/series/{}", series.series_slug),
            title: series.title,
            cover: Some(Self::get_clean_cover_url(series.thumbnail)),
            url: Some(format!("{}/series/{}", BASE_URL, series.series_slug)),
            status: Self::status(&series.status),
            description: series.description,
            tags: series.tags,
            authors: None,
            artist: None,
            content_rating: ContentRating::Safe,
            nsfw: 0,
            viewer: Viewer::Default,
            chapters: None,
            catalog: None,
        }
    }

    /// Builds a series' chapter list from its `/chapter/all` rows. `series_key` is the series
    /// key, `/series/<slug>`, which prefixes every chapter key.
    fn chapters_from_api(series_key: &str, response: Vec<ApiChapter>) -> Vec<Chapter> {
        let mut chapters = Vec::new();
        for ch in response {
            let key = format!("{}/{}", series_key, ch.chapter_slug);
            let url = format!("{}{}", BASE_URL, key);

            let chapter_number = ch
                .chapter_name
                .to_lowercase()
                .replace("chapter ", "")
                .trim()
                .trim()
                .parse::<f64>()
                .unwrap_or_default();

            let title = if let Some(t) = ch.chapter_title {
                if t.is_empty() {
                    Some(ch.chapter_name.clone())
                } else {
                    Some(t)
                }
            } else {
                Some(ch.chapter_name.clone())
            };

            chapters.push(Chapter {
                title,
                chapter: Some(chapter_number),
                url: Some(url),
                lang: Some("en".to_string()),
                paywalled: Some(ch.price > 0),
                ..Chapter::new(key, ContentKind::Images)
            });
        }
        chapters
    }
}

impl MangaProvider for LuaComic {
    fn get_search_manga_list(
        query: &str,
        page: i32,
        _filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        let order_by = "latest";
        let status = "All";

        let mut url = format!(
            "{}/query?page={}&perPage=20&series_type=Comic&orderBy={}&adult=true&status={}&tags_ids=[]",
            API_URL, page, order_by, status
        );

        if !query.is_empty() {
            url.push_str(&format!("&query_string={}", Self::urlencode(query)));
        }

        let res = Request::get(&url)
            .header("Referer", "https://luacomic.org/")
            .header("Origin", "https://luacomic.org")
            .send()?;
        
        let json: SeriesResponse = serde_json::from_slice(&res.body)
            .map_err(|_| ito_rs::Error::Host("Failed to parse API response".to_string()))?;

        let mut entries: Vec<Manga> = json.data
            .into_iter()
            .map(Self::api_series_to_manga)
            .collect();

        let mut seen = std::collections::HashSet::new();
        entries.retain(|e| seen.insert(e.key.clone()));

        let has_next_page = json.meta.current_page < json.meta.last_page;

        Ok(PageResult {
            entries,
            has_next_page,
        })
    }

    fn get_manga_list(listing: Listing, page: i32) -> Result<PageResult> {
        if listing.id.starts_with("Trending") {
            let type_param = match listing.id.as_str() {
                "TrendingDaily" => "daily",
                "TrendingWeekly" => "weekly",
                "TrendingAll" => "all",
                _ => "weekly",
            };
            let url = format!("{}/trending?type={}", API_URL, type_param);
            
            let res = Request::get(&url)
                .header("Referer", "https://luacomic.org/")
                .header("Origin", "https://luacomic.org")
                .send()?;
            
            if let Ok(series_list) = serde_json::from_slice::<Vec<ApiSeries>>(&res.body) {
                let mut entries: Vec<Manga> = series_list
                    .into_iter()
                    .map(Self::api_series_to_manga)
                    .collect();
                
                let mut seen = std::collections::HashSet::new();
                entries.retain(|e| seen.insert(e.key.clone()));
                
                return Ok(PageResult {
                    entries,
                    has_next_page: false,
                });
            } else {
                return Ok(PageResult { entries: vec![], has_next_page: false });
            }
        }

        let sort_index = match listing.id.as_str() {
            "Latest" => 0,
            "EditorsChoice" => 3,
            _ => 0,
        };
        
        let order_by = if sort_index == 3 { "total_views" } else { "latest" };
        let url = format!(
            "{}/query?page={}&perPage=20&series_type=Comic&orderBy={}&adult=true&status=All&tags_ids=[]",
            API_URL, page, order_by
        );

        let res = Request::get(&url)
            .header("Referer", "https://luacomic.org/")
            .header("Origin", "https://luacomic.org")
            .send()?;
        
        if let Ok(json) = serde_json::from_slice::<SeriesResponse>(&res.body) {
            let mut entries: Vec<Manga> = json.data
                .into_iter()
                .map(Self::api_series_to_manga)
                .collect();

            let mut seen = std::collections::HashSet::new();
            entries.retain(|e| seen.insert(e.key.clone()));

            let has_next_page = json.meta.current_page < json.meta.last_page;

            return Ok(PageResult {
                entries,
                has_next_page,
            });
        }
        
        Ok(PageResult { entries: vec![], has_next_page: false })
    }

    fn get_manga_update(
        mut manga: Manga,
        needs_details: bool,
        needs_chapters: bool,
    ) -> Result<Manga> {
        let url = format!("{}{}", BASE_URL, manga.key);
        
        if needs_details
            && let Ok(res) = Request::get(&url).send() {
                let html = Node::new(&res.body);
                
                if let Ok(nodes) = html.select("h1.text-foreground")
                    && let Some(n) = nodes.first()
                        && let Ok(t) = n.text() { manga.title = t; }
                
                if let Ok(nodes) = html.select("div.rounded.overflow-hidden img")
                    && let Some(n) = nodes.first()
                        && let Ok(Some(src)) = n.attr("src") {
                            let abs_src = if src.starts_with("http") { src } else { format!("{}{}", BASE_URL, src) };
                            manga.cover = Some(Self::get_clean_cover_url(abs_src));
                        }
                
                if let Ok(nodes) = html.select("meta[name='description']")
                    && let Some(n) = nodes.first()
                        && let Ok(Some(content)) = n.attr("content") {
                            manga.description = Some(content);
                        }
                
                if let Ok(nodes) = html.select("span.uppercase")
                    && let Some(n) = nodes.first()
                        && let Ok(s) = n.text() {
                            manga.status = match s.to_lowercase().as_str() {
                                "ongoing" => Status::Ongoing,
                                "completed" => Status::Completed,
                                "hiatus" => Status::Hiatus,
                                _ => Status::Unknown,
                            };
                        }
                manga.viewer = Viewer::Webtoon;

                if let Ok(nodes) = html.select("div.space-y-2.rounded.p-5")
                    && let Some(details_box) = nodes.first()
                        && let Ok(divs) = details_box.select("div.flex.justify-between") {
                            for div in divs {
                                if let Ok(spans) = div.select("span.text-muted-foreground:first-child")
                                    && let Some(label_span) = spans.first()
                                        && let Ok(label) = label_span.text()
                                            && label.contains("Author")
                                                && let Ok(last_spans) = div.select("span:last-child")
                                                    && let Some(last_span) = last_spans.first()
                                                        && let Ok(auth) = last_span.text() {
                                                            manga.authors = Some(vec![auth]);
                                                        }
                            }
                        }
            }

        if needs_chapters {
            let slug = manga.key.replace("/series/", "");
            let api_url = format!("{}/chapter/all/{}", API_URL, slug);
            
            if let Ok(res) = Request::get(&api_url).send()
                && let Ok(response) = serde_json::from_slice::<Vec<ApiChapter>>(&res.body) {
                    manga.chapters = Some(Self::chapters_from_api(&manga.key, response));
                }
        }

        Ok(manga)
    }

    fn get_page_list(_manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
        let url = format!("{}{}", BASE_URL, chapter.key);
        let res = Request::get(&url).send()?;
        let response = String::from_utf8_lossy(&res.body).into_owned();
        
        let marker_escaped = r#"\"chapter_data\":{\"images\":["#;
        if let Some(start_idx) = response.find(marker_escaped) {
            let array_start = start_idx + marker_escaped.len();
            if let Some(array_end) = response[array_start..].find("]") {
                let json_array = &response[array_start..array_start + array_end];
                let pages: Vec<Page> = json_array.split(',')
                    .filter_map(|s: &str| {
                        let clean = s.trim().replace("\\\"", "").replace("\"", "").replace("\\", "");
                        if clean.is_empty() { return None; }
                        Some(Page {
                            index: 0,
                            content: PageContent::Url(Self::get_clean_cover_url(clean)),
                            has_description: false,
                            description: None,
                            headers: None,
                        })
                    })
                    .enumerate()
                    .map(|(i, mut p)| {
                        p.index = i as i32;
                        p
                    })
                    .collect();
                if !pages.is_empty() {
                    return Ok(pages);
                }
            }
        }

        let marker_unescaped = r#""chapter_data":{"images":["#;
        if let Some(start_idx) = response.find(marker_unescaped) {
            let array_start = start_idx + marker_unescaped.len();
            if let Some(array_end) = response[array_start..].find("]") {
                let json_array = &response[array_start..array_start + array_end];
                let pages: Vec<Page> = json_array.split(',')
                    .filter_map(|s: &str| {
                        let clean = s.trim().trim_matches('"').replace("\\", "");
                        if clean.is_empty() { return None; }
                        Some(Page {
                            index: 0,
                            content: PageContent::Url(Self::get_clean_cover_url(clean)),
                            has_description: false,
                            description: None,
                            headers: None,
                        })
                    })
                    .enumerate()
                    .map(|(i, mut p)| {
                        p.index = i as i32;
                        p
                    })
                    .collect();
                if !pages.is_empty() {
                    return Ok(pages);
                }
            }
        }

        let html = Node::new(&res.body);
        
        let mut pages: Vec<Page> = Vec::new();
        if let Ok(nodes) = html.select("link[rel='preload'][as='image']") {
            for el in nodes {
                if let Ok(Some(url)) = el.attr("href") {
                    if url.is_empty() { continue; }
                    if url.contains("/uploads/series/") || url.contains("media.luacomic.org") {
                        pages.push(Page {
                            index: pages.len() as i32,
                            content: PageContent::Url(Self::get_clean_cover_url(url)),
                            has_description: false,
                            description: None,
                            headers: None,
                        });
                    }
                }
            }
        }

        if !pages.is_empty() {
            return Ok(pages);
        }

        if let Ok(nodes) = html.select("div.flex.flex-col.justify-center.items-center > img") {
            for el in nodes {
                let url = el.attr("src").unwrap_or_default().unwrap_or_default();
                let data_src = el.attr("data-src").unwrap_or_default().unwrap_or_default();
                
                let final_url = if url.is_empty() || url.starts_with("data:") {
                    data_src
                } else {
                    url
                };
                
                if final_url.is_empty() { continue; }
                
                pages.push(Page {
                    index: pages.len() as i32,
                    content: PageContent::Url(Self::get_clean_cover_url(final_url)),
                    has_description: false,
                    description: None,
                    headers: None,
                });
            }
        }

        Ok(pages)
    }

    fn get_home() -> Result<HomeLayout> {
        home::home()
    }

    fn handle_url(url: &str) -> Result<LinkValue> {
        let key = url.strip_prefix(BASE_URL).unwrap_or(url);
        
        if key.contains("/chapter-") || key.split('/').count() > 3 {
            let parts: Vec<&str> = key.split('/').collect();
            if parts.len() >= 4 && parts[1] == "series" {
                let manga_key = format!("/series/{}", parts[2]);
                
                return Ok(LinkValue::Manga(Manga {
                    key: manga_key,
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
                }));
            }
        } else if key.starts_with("/series/") {
            return Ok(LinkValue::Manga(Manga {
                key: key.to_string(),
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
            }));
        }

        Err(ito_rs::Error::Host("Invalid URL".to_string()))
    }
}

export_manga_plugin!(LuaComic);

#[cfg(test)]
mod tests {
    use super::*;

    const SERIES_KEY: &str = "/series/the-snow-leopard-baby-of-the-black-leopard-family";

    #[test]
    fn chapter_keys_are_stable() {
        let rows: Vec<ApiChapter> = serde_json::from_str(include_str!("fixtures/chapter_all.json"))
            .expect("fixture parses");
        let keys: Vec<String> = LuaComic::chapters_from_api(SERIES_KEY, rows)
            .into_iter()
            .map(|c| c.key)
            .collect();
        let expected: Vec<String> = [
            "chapter-83-3",
            "chapter-83-2",
            "chapter-83",
            "chapter-82",
            "chapter-76-1",
            "chapter-76",
        ]
        .iter()
        .map(|slug| format!("{SERIES_KEY}/{slug}"))
        .collect();
        assert_eq!(keys, expected);
    }
}
