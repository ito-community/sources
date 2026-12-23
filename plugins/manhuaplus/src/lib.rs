//! ManhuaPlus catalog and reader for the original .com site.
mod dates;
mod home;
mod search;
#[cfg(target_arch = "wasm32")]
use ito_rs::export_plugin;
use ito_rs::{
    Error, Result,
    models::manga::{ContentRating, Manga, Status, Viewer},
    models::*,
    net::Request,
    provider::SourceProvider,
};
use scraper::{ElementRef, Html, Selector};
use std::collections::{HashMap, HashSet};

const ORIGIN: &str = "https://manhuaplus.com";
const CDN: &str = "https://cdn.manhuaplus.com";
const REFERER: &str = "https://manhuaplus.com/";
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
fn image_headers(referer: &str) -> HashMap<String, String> {
    HashMap::from([
        ("Referer".into(), referer.into()),
        ("User-Agent".into(), USER_AGENT.into()),
        (
            "Accept".into(),
            "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8".into(),
        ),
    ])
}
/// Catalog and reader provider for ManhuaPlus.
pub struct ManhuaPlus;

fn selector(value: &str) -> Result<Selector> {
    Selector::parse(value).map_err(|_| Error::Host("Invalid ManhuaPlus selector".into()))
}
fn text(node: ElementRef<'_>) -> String {
    node.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn first_text(root: &Html, css: &str) -> Result<Option<String>> {
    Ok(root
        .select(&selector(css)?)
        .map(text)
        .find(|s| !s.is_empty()))
}
fn site_path(url: &str) -> Option<&str> {
    let path = if url.starts_with('/') && !url.starts_with("//") {
        url
    } else {
        url.strip_prefix(ORIGIN)
            .or_else(|| url.strip_prefix("https://www.manhuaplus.com"))?
    };
    if !path.starts_with('/') {
        return None;
    }
    Some(path.split(['?', '#']).next().unwrap_or(path))
}
fn slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
fn series_path(url: &str) -> Option<String> {
    let value = site_path(url)?
        .strip_prefix("/manga/")?
        .trim_end_matches('/');
    (slug(value) && value != "page").then(|| format!("/manga/{value}/"))
}
fn chapter_path(url: &str) -> Option<String> {
    let value = site_path(url)?
        .strip_prefix("/manga/")?
        .trim_end_matches('/');
    let (series, chapter) = value.split_once('/')?;
    (slug(series) && slug(chapter) && chapter.starts_with("chapter-"))
        .then(|| format!("/manga/{series}/{chapter}/"))
}
fn image_url(value: &str) -> Option<String> {
    let value = value.trim();
    let url = if value.starts_with("//") {
        format!("https:{value}")
    } else if value.starts_with("/wp-content/uploads/") {
        format!("{ORIGIN}{value}")
    } else {
        value.to_owned()
    };
    if url.starts_with(&format!("{ORIGIN}/wp-content/uploads/"))
        || url.starts_with(&format!("{CDN}/"))
    {
        Some(url)
    } else {
        None
    }
}
/// Hosting suffix of the WordPress.com media accounts that older chapters embed their pages from,
/// as in `https://<account>.files.wordpress.com/2020/08/001.jpg`.
const WORDPRESS_FILES_SUFFIX: &str = ".files.wordpress.com";
/// Longest DNS label, which bounds a WordPress.com account name.
const MAX_ACCOUNT_LEN: usize = 63;
/// A reader page hosted on one of the site's WordPress.com media accounts.
///
/// Hosts only fetch from fixed origins and refuse cross-origin redirects, while the account names
/// are many and change with the catalog, so these images are fetched by the plugin itself rather
/// than listed as native origins. The shape is validated strictly: HTTPS, one account label,
/// `/YYYY/MM/<file>` with an image extension, and no query, port, credentials or traversal.
struct WordpressImage<'a> {
    account: &'a str,
    /// `YYYY/MM/<file>` below the account's uploads directory.
    file: &'a str,
}
impl<'a> WordpressImage<'a> {
    fn parse(value: &'a str) -> Option<Self> {
        let rest = value.trim().strip_prefix("https://")?;
        let (host, path) = rest.split_once('/')?;
        let account = host.strip_suffix(WORDPRESS_FILES_SUFFIX)?;
        let account_ok = !account.is_empty()
            && account.len() <= MAX_ACCOUNT_LEN
            && !account.starts_with('-')
            && !account.ends_with('-')
            && account
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-');
        let mut parts = path.split('/');
        let (year, month, name) = (parts.next()?, parts.next()?, parts.next()?);
        let dated =
            |part: &str, len: usize| part.len() == len && part.bytes().all(|c| c.is_ascii_digit());
        let name_ok = !name.starts_with('.')
            && !name.contains("..")
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            && name.rsplit_once('.').is_some_and(|(stem, ext)| {
                !stem.is_empty()
                    && ["jpg", "jpeg", "png", "webp", "gif", "avif"]
                        .iter()
                        .any(|known| ext.eq_ignore_ascii_case(known))
            });
        (account_ok && parts.next().is_none() && dated(year, 4) && dated(month, 2) && name_ok)
            .then_some(Self {
                account,
                file: path,
            })
    }
    /// The URL the site's own media host answers directly, without redirecting to it.
    fn fetch_url(&self) -> String {
        format!(
            "https://{}.wordpress.com/wp-content/uploads/{}",
            self.account, self.file
        )
    }
}
/// Accepts an image address as the reader advertises it, or `None` for anything off-site.
fn page_image_url(value: &str) -> Option<String> {
    image_url(value).or_else(|| {
        WordpressImage::parse(value)?;
        Some(value.trim().to_owned())
    })
}
/// The address to request for an accepted image address.
fn image_fetch_url(value: &str) -> Option<String> {
    image_url(value).or_else(|| WordpressImage::parse(value).map(|image| image.fetch_url()))
}
/// Where an image is shown. Covers want a mid-size rendition; reader pages keep their own source.
#[derive(Clone, Copy)]
enum ImageUse {
    Cover,
    Page,
}
impl ImageUse {
    /// Covers come from the site's own hosts; reader pages may also come from its media accounts.
    fn accept(self, value: &str) -> Option<String> {
        match self {
            Self::Cover => image_url(value),
            Self::Page => page_image_url(value),
        }
    }
}
fn image(node: ElementRef<'_>, usage: ImageUse) -> Option<String> {
    // Use only URLs actually advertised by the site, not guessed original filenames.
    let candidates: Vec<_> = ["data-srcset", "srcset"]
        .into_iter()
        .filter_map(|key| node.value().attr(key))
        .flat_map(|set| set.split(','))
        .filter_map(|part| {
            let mut fields = part.split_whitespace();
            let url = usage.accept(fields.next()?)?;
            let width = fields.next()?.strip_suffix('w')?.parse::<u32>().ok()?;
            Some((width, url))
        })
        .collect();
    let widest = || {
        candidates
            .iter()
            .max_by_key(|(width, _)| *width)
            .map(|(_, url)| url.clone())
    };
    let declared = || {
        ["data-src", "data-lazy-src", "src"]
            .into_iter()
            .find_map(|key| node.value().attr(key).and_then(|value| usage.accept(value)))
    };
    match usage {
        ImageUse::Cover => candidates
            .iter()
            .filter(|(width, _)| *width >= 350)
            .min_by_key(|(width, _)| *width)
            .map(|(_, url)| url.clone())
            .or_else(widest)
            .or_else(declared),
        ImageUse::Page => declared().or_else(widest),
    }
}
fn check_response(status: u16, html: &str) -> Result<()> {
    // These are challenge-page markers, not ordinary embedded captcha widgets.
    if html.contains("cf-chl-")
        || html.contains("<title>Just a moment")
        || html.contains("<title>Attention Required!")
    {
        return Err(Error::NeedsLogin(
            "Open ManhuaPlus in the source browser to complete site verification".into(),
        ));
    }
    match status {
        200..=299 => Ok(()),
        401 => Err(Error::NeedsLogin(
            "Sign in to ManhuaPlus in the source browser".into(),
        )),
        403 => Err(Error::Server("ManhuaPlus denied the request".into())),
        404 => Err(Error::NotFound("ManhuaPlus page was not found".into())),
        _ => Err(Error::Server(format!("ManhuaPlus returned HTTP {status}"))),
    }
}
fn response_document(response: ito_rs::net::NetResponse) -> Result<(String, Option<f64>)> {
    let now = response
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("date"))
        .and_then(|(_, value)| dates::http_date(value));
    let html = String::from_utf8(response.body)
        .map_err(|_| Error::Host("ManhuaPlus returned invalid HTML".into()))?;
    check_response(response.status as u16, &html)?;
    Ok((html, now))
}
fn page_request(path: &str) -> Request {
    let mut req = Request::get(format!("{ORIGIN}{path}"));
    req.header("Referer", REFERER)
        .header("User-Agent", USER_AGENT);
    req
}
fn request_dated(path: &str) -> Result<(String, Option<f64>)> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(Error::Unsupported);
    }
    response_document(page_request(path).send()?)
}
fn request(path: &str) -> Result<String> {
    request_dated(path).map(|(html, _)| html)
}
fn manga(path: &str, title: String, cover: Option<String>) -> Manga {
    Manga {
        key: path
            .trim_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .into(),
        title,
        authors: None,
        artist: None,
        description: None,
        tags: None,
        cover,
        url: Some(format!("{ORIGIN}{path}")),
        status: Status::Unknown,
        content_rating: ContentRating::Suggestive,
        nsfw: 0,
        viewer: Viewer::Webtoon,
        chapters: None,
        catalog: None,
    }
}
fn entries(root: &Html) -> Result<Vec<MediaEntry>> {
    let cards = selector(".page-item-detail, .row.c-tabs-item__content")?;
    let links = selector(".item-thumb a[href], .tab-thumb a[href], .post-title a[href]")?;
    let images = selector("img")?;
    let titles = selector(".post-title a")?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for card in root.select(&cards) {
        let Some((a, path)) = card
            .select(&links)
            .find_map(|a| Some((a, series_path(a.value().attr("href")?)?)))
        else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let title = card
            .select(&titles)
            .map(text)
            .find(|s| !s.is_empty())
            .or_else(|| a.value().attr("title").map(str::to_owned))
            .unwrap_or_else(|| text(a));
        if title.is_empty() {
            continue;
        }
        out.push(MediaEntry::Manga(manga(
            &path,
            title,
            card.select(&images)
                .find_map(|img| image(img, ImageUse::Cover)),
        )));
    }
    Ok(out)
}
fn parse_listing(html: &str, search: bool) -> Result<MediaPageResult> {
    check_response(200, html)?;
    let root = Html::parse_document(html);
    // Search pages have sidebar recommendations which are not search results.
    let scoped = if search {
        root.select(&selector(".search-wrap")?)
            .next()
            .map(|n| Html::parse_fragment(&n.inner_html()))
    } else {
        None
    };
    let result_root = scoped.as_ref().unwrap_or(&root);
    let entries = entries(result_root)?;
    let empty_search = search
        && root
            .select(&selector(".search-no-results, .search-wrap.no-results")?)
            .next()
            .is_some();
    if entries.is_empty() && !empty_search {
        return Err(Error::Html(
            "ManhuaPlus catalog markup was not found".into(),
        ));
    }
    let has_next_page = root
        .select(&selector(".wp-pagenavi a.nextpostslink[rel='next']")?)
        .next()
        .is_some();
    Ok(MediaPageResult {
        entries,
        has_next_page,
    })
}
fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}
fn listing_path(page: i32, query: Option<&str>) -> Result<String> {
    if page < 1 {
        return Err(Error::Host("Page numbers start at one".into()));
    }
    Ok(match query {
        Some(query) if page == 1 => format!("/?s={}&post_type=wp-manga", encode(query)),
        Some(query) => format!("/page/{page}/?s={}&post_type=wp-manga", encode(query)),
        None if page == 1 => "/manga/".into(),
        None => format!("/manga/page/{page}/"),
    })
}
fn chapter_number(label: &str, path: &str) -> Option<f64> {
    let lower = label.to_ascii_lowercase();
    let rest = lower
        .find("chapter")
        .map(|i| lower[i + 7..].trim_start_matches([' ', ':', '#']));
    let from_label = rest.and_then(|s| {
        let end = s
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(s.len());
        s[..end].parse::<f64>().ok()
    });
    from_label
        .or_else(|| {
            path.split("/chapter-")
                .nth(1)?
                .trim_end_matches('/')
                .replace('-', ".")
                .parse()
                .ok()
        })
        .filter(|n| n.is_finite() && *n >= 0.0 && *n <= ito_rs::catalog::MAX_ABS_NUMBER)
}
fn chapters(root: &Html, now: Option<f64>) -> Result<(Vec<Chapter>, bool)> {
    let mut chapters = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped = false;
    let anchors = selector("a[href]")?;
    let locks = selector(".chapter-lock, .chapter-locked, .fa-lock, .ion-locked")?;
    for row in root.select(&selector(
        ".listing-chapters_wrap ul.main.version-chap li.wp-manga-chapter",
    )?) {
        let Some((anchor, path)) = row
            .select(&anchors)
            .find_map(|a| Some((a, chapter_path(a.value().attr("href")?)?)))
        else {
            skipped = true;
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let title = text(anchor);
        let locked = row.select(&locks).next().is_some()
            || row
                .value()
                .classes()
                .any(|c| matches!(c, "locked" | "chapter-locked"))
            || row.value().attr("data-locked") == Some("true");
        chapters.push(Chapter {
            title: Some(title.clone()),
            chapter: chapter_number(&title, &path),
            date_updated: row
                .select(&selector(".chapter-release-date")?)
                .next()
                .and_then(|node| dates::parse(&text(node), now)),
            url: Some(format!("{ORIGIN}{path}")),
            lang: Some("en".into()),
            paywalled: Some(locked),
            ..Chapter::new(path.clone(), ContentKind::Images)
        });
    }
    if chapters.is_empty() {
        return Err(Error::Html("ManhuaPlus chapter list was not found".into()));
    }
    // Publication order occasionally puts a numbered chapter at the bottom of the list.
    chapters.reverse();
    chapters.sort_by(|a, b| match (a.chapter, b.chapter) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    Ok((chapters, skipped))
}
/// The synopsis with its paragraphs kept apart; a synopsis without paragraph markup is its plain text.
fn description(root: &Html) -> Result<Option<String>> {
    let Some(node) = root
        .select(&selector(".description-summary .summary__content")?)
        .next()
    else {
        return Ok(None);
    };
    let paragraphs: Vec<_> = node
        .select(&selector("p")?)
        .map(text)
        .filter(|s| !s.is_empty())
        .collect();
    let joined = if paragraphs.is_empty() {
        text(node)
    } else {
        paragraphs.join("\n\n")
    };
    Ok((!joined.is_empty()).then_some(joined))
}
fn parse_update(
    m: Manga,
    html: &str,
    details: bool,
    units: bool,
    now: Option<f64>,
) -> Result<Manga> {
    check_response(200, html)?;
    parse_update_root(m, &Html::parse_document(html), details, units, now)
}
fn parse_update_root(
    mut m: Manga,
    root: &Html,
    details: bool,
    units: bool,
    now: Option<f64>,
) -> Result<Manga> {
    if details {
        m.title = first_text(root, ".post-title h1, .post-title h2, h1")?
            .ok_or_else(|| Error::Html("ManhuaPlus series title was not found".into()))?;
        m.cover = root
            .select(&selector(".summary_image img")?)
            .find_map(|img| image(img, ImageUse::Cover));
        m.description = description(root)?;
        m.tags = Some(
            root.select(&selector(".genres-content a")?)
                .map(text)
                .filter(|s| !s.is_empty())
                .collect(),
        );
        let authors: Vec<_> = root
            .select(&selector(".author-content a")?)
            .map(text)
            .filter(|s| !s.is_empty())
            .collect();
        m.authors = (!authors.is_empty()).then_some(authors);
        let artists: Vec<_> = root
            .select(&selector(".artist-content a")?)
            .map(text)
            .filter(|s| !s.is_empty())
            .collect();
        m.artist = if artists.is_empty() {
            first_text(root, ".artist-content")?
        } else {
            Some(artists.join(", "))
        };
        for row in root.select(&selector(".post-content_item")?) {
            let heading = row
                .select(&selector(".summary-heading")?)
                .map(text)
                .collect::<String>()
                .to_lowercase();
            if heading.contains("status") {
                let value = row
                    .select(&selector(".summary-content")?)
                    .map(text)
                    .collect::<String>()
                    .to_lowercase();
                m.status = if value.contains("completed") {
                    Status::Completed
                } else if value.contains("ongoing") {
                    Status::Ongoing
                } else if value.contains("cancel") {
                    Status::Cancelled
                } else if value.contains("on hold") {
                    Status::Hiatus
                } else {
                    Status::Unknown
                };
            }
        }
    }
    if units {
        let (found_chapters, skipped) = chapters(root, now)?;
        m.chapters = Some(found_chapters);
        m.catalog = Some(ChapterCatalog {
            scope: CatalogScope::Visible,
            completeness: if skipped {
                CatalogCompleteness::Partial
            } else {
                CatalogCompleteness::Complete
            },
        });
    }
    Ok(m)
}
fn update(entry: MediaEntry, details: bool, units: bool) -> Result<MediaEntry> {
    let MediaEntry::Manga(m) = entry else {
        return Err(Error::Unsupported);
    };
    if !details && !units {
        return Ok(MediaEntry::Manga(m));
    }
    let path = m
        .url
        .as_deref()
        .and_then(series_path)
        .or_else(|| series_path(&format!("/manga/{}/", m.key)))
        .ok_or(Error::Unsupported)?;
    let (html, now) = request_dated(&path)?;
    parse_update(m, &html, details, units, now).map(MediaEntry::Manga)
}
/// The reader's part of a chapter page: from its `reading-content` element to the next chapter picker, or to the
/// end. The rest of the page carries pickers listing every chapter of the series, megabytes for a long one, and
/// parsing them all is most of a chapter's load time.
fn reader_section(html: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(offset) = html[from..].find("<div") {
        let start = from + offset;
        let tag_end = start + html[start..].find('>')?;
        if has_class(&html[start..tag_end], "reading-content") {
            let end = html[tag_end..]
                .find("<select")
                .map_or(html.len(), |i| tag_end + i);
            return Some(&html[start..end]);
        }
        from = tag_end;
    }
    None
}
/// Whether the opening tag `tag` has `class` among its class names.
fn has_class(tag: &str, class: &str) -> bool {
    let Some(index) = tag.find("class=") else {
        return false;
    };
    let rest = &tag[index + "class=".len()..];
    let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        return false;
    };
    rest[1..]
        .split(quote)
        .next()
        .is_some_and(|names| names.split_ascii_whitespace().any(|name| name == class))
}
fn reader_pages(html: &str, path: &str) -> Result<Vec<Page>> {
    check_response(200, html)?;
    let reader = selector(".reading-content")?;
    // The whole page is only parsed when the reader section can't be found on its own.
    let root = reader_section(html)
        .map(Html::parse_fragment)
        .filter(|section| section.select(&reader).next().is_some())
        .unwrap_or_else(|| Html::parse_document(html));
    let content = root
        .select(&reader)
        .next()
        .ok_or_else(|| Error::Html("ManhuaPlus reader content was not found".into()))?;
    // Lock markers only count inside the reader; page chrome can carry unrelated widgets.
    if content
        .select(&selector(
            ".chapter-locked, .chapter-lock, .wp-manga-chapter-paywall",
        )?)
        .next()
        .is_some()
    {
        return Err(Error::NeedsLogin(
            "This ManhuaPlus chapter requires signing in on the website".into(),
        ));
    }
    let mut pages = Vec::new();
    let mut seen = HashSet::new();
    for node in content.select(&selector("img")?) {
        // Embedded advertising is not a reader page, even when it uses the site's CDN.
        if node.ancestors().filter_map(ElementRef::wrap).any(|a| {
            a.value()
                .classes()
                .any(|c| matches!(c, "ads" | "adsbygoogle" | "ad-container" | "code-block"))
        }) {
            continue;
        }
        let Some(url) = image(node, ImageUse::Page) else {
            continue;
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        let referer = if url.starts_with(&format!("{CDN}/")) {
            REFERER.to_owned()
        } else {
            format!("{ORIGIN}{path}")
        };
        pages.push(Page {
            index: pages.len() as i32,
            content: PageContent::Url(url),
            has_description: false,
            description: None,
            headers: Some(image_headers(&referer)),
        });
    }
    // Prose is only a fallback for a chapter with no reader image at all. Image chapters share
    // the same wrapper class, so their text is never used in place of invalid images.
    if pages.is_empty() {
        if content.select(&selector("img")?).next().is_some() {
            return Err(Error::Html(
                "ManhuaPlus reader images were not valid".into(),
            ));
        }
        for paragraph in content.select(&selector(".text-left p, .text-right p, p")?) {
            if paragraph.ancestors().filter_map(ElementRef::wrap).any(|a| {
                a.value()
                    .classes()
                    .any(|c| matches!(c, "ads" | "ad-container" | "code-block"))
            }) {
                continue;
            }
            let value = text(paragraph);
            if !value.is_empty() {
                pages.push(Page {
                    index: pages.len() as i32,
                    content: PageContent::Text(value),
                    has_description: false,
                    description: None,
                    headers: None,
                });
            }
        }
    }
    if pages.is_empty() {
        return Err(Error::Html(
            "ManhuaPlus chapter pages were not found".into(),
        ));
    }
    Ok(pages)
}
fn browse_listing() -> Listing {
    Listing {
        id: "manga".into(),
        name: "All manga".into(),
        kind: 0,
    }
}
impl SourceProvider for ManhuaPlus {
    const KINDS: &'static [MediaKind] = &[MediaKind::Manga];
    fn get_home() -> Result<HomeLayout> {
        home::get()
    }
    fn get_listing(listing: Listing, page: i32) -> Result<MediaPageResult> {
        let path = home::listing_path(&listing.id, page)?;
        parse_listing(&request(&path)?, false)
    }
    fn search(
        query: &str,
        page: i32,
        kind: Option<MediaKind>,
        filters: Vec<FilterItem>,
    ) -> Result<MediaPageResult> {
        if kind.is_some_and(|k| k != MediaKind::Manga) {
            return Err(Error::Unsupported);
        }
        parse_listing(&request(&search::path(query, page, &filters)?)?, true)
    }
    fn get_search_capabilities(
        kind: Option<MediaKind>,
    ) -> Result<ito_rs::controls::SearchCapabilities> {
        if kind.is_some_and(|k| k != MediaKind::Manga) {
            return Err(Error::Unsupported);
        }
        match request("/?s=&post_type=wp-manga") {
            Ok(html) => search::capabilities(&html),
            Err(_) => Ok(search::fallback_capabilities()),
        }
    }
    fn get_search_suggestions(
        query: &str,
        kind: Option<MediaKind>,
    ) -> Result<Vec<ito_rs::controls::SearchSuggestion>> {
        if kind.is_some_and(|k| k != MediaKind::Manga) {
            return Err(Error::Unsupported);
        }
        search::suggest(query)
    }
    fn get_media_update(entry: MediaEntry, details: bool, units: bool) -> Result<MediaEntry> {
        update(entry, details, units)
    }
    fn get_chapter_pages(_entry: MediaEntry, chapter: Chapter) -> Result<Vec<Page>> {
        if chapter.paywalled == Some(true) {
            return Err(Error::NeedsLogin(
                "This ManhuaPlus chapter requires signing in on the website".into(),
            ));
        }
        let path = chapter
            .url
            .as_deref()
            .and_then(chapter_path)
            .or_else(|| chapter_path(&chapter.key))
            .ok_or(Error::Unsupported)?;
        reader_pages(&request(&path)?, &path)
    }
    fn handle_url(url: &str) -> Result<LinkValue> {
        if site_path(url) == Some("/manga/") {
            return Ok(LinkValue::Listing(browse_listing()));
        }
        let path = series_path(url)
            .or_else(|| {
                chapter_path(url)
                    .and_then(|p| p.rsplit_once("/chapter-").map(|(s, _)| format!("{s}/")))
            })
            .ok_or(Error::Unsupported)?;
        let entry = update(
            MediaEntry::Manga(manga(&path, String::new(), None)),
            true,
            true,
        )?;
        match entry {
            MediaEntry::Manga(m) => Ok(LinkValue::Manga(m)),
            _ => Err(Error::Unsupported),
        }
    }
    fn get_image_origins() -> Result<Vec<String>> {
        Ok(vec![ORIGIN.into(), CDN.into()])
    }
    fn get_image_request(url: &str) -> Result<PluginImageRequest> {
        let url = image_url(url).ok_or(Error::Unsupported)?;
        Ok(PluginImageRequest {
            url,
            headers: Some(image_headers(REFERER)),
        })
    }
    /// Serves the images a native fetch can't: those on the site's WordPress.com media accounts.
    /// Hosts without native image requests also route the site's own images through here.
    fn handle_image(url: &str) -> Result<Vec<u8>> {
        let url = image_fetch_url(url).ok_or_else(|| {
            Error::Host("ManhuaPlus images come only from the site's own image hosts".into())
        })?;
        let mut request = Request::get(url);
        for (key, value) in image_headers(REFERER) {
            request.header(&key, &value);
        }
        let response = request.send()?;
        if !(200..300).contains(&response.status) {
            return Err(Error::Server(format!(
                "ManhuaPlus image returned HTTP {}",
                response.status
            )));
        }
        let is_image = response.headers.iter().any(|(key, value)| {
            key.eq_ignore_ascii_case("content-type")
                && value.trim().to_ascii_lowercase().starts_with("image/")
        });
        if !is_image || response.body.is_empty() {
            return Err(Error::Server("ManhuaPlus image was not an image".into()));
        }
        Ok(response.body)
    }
}
#[cfg(target_arch = "wasm32")]
export_plugin!(ManhuaPlus);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_identity_and_pagination() {
        assert_eq!(
            series_path("https://manhuaplus.com/manga/example/?x=1#read").as_deref(),
            Some("/manga/example/")
        );
        assert!(series_path("https://manhuaplus.com.evil/manga/example/").is_none());
        assert!(chapter_path("https://manhuaplus.org/manga/example/chapter-1/").is_none());
        assert_eq!(
            chapter_path("/manga/example/chapter-536-1/#reader").as_deref(),
            Some("/manga/example/chapter-536-1/")
        );
        assert_eq!(listing_path(2, None).unwrap(), "/manga/page/2/");
        assert_eq!(
            listing_path(3, Some("a & b")).unwrap(),
            "/page/3/?s=a%20%26%20b&post_type=wp-manga"
        );
        assert!(listing_path(0, None).is_err());
    }
    #[test]
    fn complete_chapters_reverse_deduplicate_and_keep_fractional_zero() {
        let root = Html::parse_document(
            r#"<div class="listing-chapters_wrap"><ul class="main version-chap">
          <li class="wp-manga-chapter"><a href="/manga/example/chapter-536-1/">Chapter536.1</a></li>
          <li class="wp-manga-chapter"><a href="/manga/example/chapter-2/">Chapter 2</a></li>
          <li class="wp-manga-chapter"><a href="/manga/example/chapter-2/">Chapter 2</a></li>
          <li class="wp-manga-chapter"><a href="javascript:void(0)">Bad link</a></li>
          <li class="wp-manga-chapter locked"><a href="/manga/example/chapter-0/">Chapter 0</a></li>
          </ul></div>"#,
        );
        let (rows, partial) = chapters(&root, None).unwrap();
        assert!(partial);
        assert_eq!(
            rows.iter().map(|c| c.chapter).collect::<Vec<_>>(),
            [Some(0.0), Some(2.0), Some(536.1)]
        );
        assert_eq!(rows[0].paywalled, Some(true));
        assert_eq!(rows[1].paywalled, Some(false));
        assert_eq!(chapter_number("Chapter 0.5: Opening", "/bad"), Some(0.5));
    }
    #[test]
    fn chapter_keys_are_frozen() {
        let root = Html::parse_document(include_str!("../tests/fixtures/chapter_list.html"));
        let (chapters, partial) = chapters(&root, None).unwrap();
        assert!(!partial);
        let keys = chapters.into_iter().map(|c| c.key).collect::<Vec<_>>();
        assert_eq!(
            keys,
            [
                "/manga/i-am-the-fated-villain/chapter-366/",
                "/manga/i-am-the-fated-villain/chapter-367/",
                "/manga/i-am-the-fated-villain/chapter-368/",
                "/manga/i-am-the-fated-villain/chapter-369/",
            ]
        );
    }
    #[test]
    fn reader_accepts_cdn_despite_text_wrapper_and_excludes_ads() {
        let html = r#"<div class="read-container"><img src="https://cdn.manhuaplus.com/ad.jpg">
        <div class="reading-content"><div class="text-left"><p><img src="https://cdn.manhuaplus.com/2026/01/a.jpg"></p>
        <div class="code-block"><img src="https://cdn.manhuaplus.com/ad2.jpg"></div>
        <img data-src="https://manhuaplus.com/wp-content/uploads/b.jpg" src="placeholder">
        <img src="https://cdn.manhuaplus.com/2026/01/a.jpg"><img src="https://advert.invalid/a.jpg"></div></div></div>"#;
        let pages = reader_pages(html, "/manga/example/chapter-1/").unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages.iter().map(|p| p.index).collect::<Vec<_>>(), [0, 1]);
        assert!(matches!(&pages[0].content, PageContent::Url(url) if url.ends_with("/a.jpg")));
        assert_eq!(pages[0].headers.as_ref().unwrap()["Referer"], REFERER);
        assert!(image_url("https://cdn.manhuaplus.com.evil/a.jpg").is_none());
        assert!(image_url("https://manhuaplus.com/logo.jpg").is_none());
    }
    #[test]
    fn text_and_blocked_pages_are_not_empty_success() {
        let pages = reader_pages("<div class='reading-content'><p>First &amp; paragraph.</p><p>Second paragraph.</p></div>", "/manga/example/chapter-1/").unwrap();
        assert!(matches!(&pages[0].content, PageContent::Text(t) if t == "First & paragraph."));
        assert!(reader_pages("<div class='reading-content'></div>", "/").is_err());
        assert!(reader_pages("<div class='reading-content'><p>Caption.</p><img src='https://advert.invalid/a.jpg'></div>", "/").is_err());
        assert!(matches!(
            check_response(403, "<title>Just a moment</title><div id='cf-chl-test'>"),
            Err(Error::NeedsLogin(_))
        ));
        assert!(matches!(
            check_response(403, "Forbidden"),
            Err(Error::Server(_))
        ));
        assert!(matches!(
            reader_pages(
                "<div class='reading-content'><div class='chapter-locked'></div></div>",
                "/"
            ),
            Err(Error::NeedsLogin(_))
        ));
        assert!(
            reader_pages("<div class='chapter-locked'></div><div class='reading-content'><img src='https://cdn.manhuaplus.com/2026/01/a.jpg'></div>", "/manga/example/chapter-1/").is_ok()
        );
    }
    #[test]
    fn reader_section_skips_the_chapter_pickers_and_finds_the_exact_reader() {
        let picker = format!(
            "<select class='single-chapter-select'>{}</select>",
            "<option data-redirect='/manga/example/chapter-9/'>Chapter 9</option>".repeat(500)
        );
        let html = format!(
            "<style>.reading-content{{color:red}}</style><div class=\"c-page reading-content-wrap\">{picker}\
             <div class=\"reading-content\"><img src=\"https://cdn.manhuaplus.com/2026/01/a.jpg\"></div>{picker}</div>"
        );
        let section = reader_section(&html).unwrap();
        assert!(section.starts_with("<div class=\"reading-content\">"));
        assert!(!section.contains("<option"));
        let pages = reader_pages(&html, "/manga/example/chapter-1/").unwrap();
        assert_eq!(pages.len(), 1);
        assert!(reader_section("<div class='reading-content-wrap'><p>x</p></div>").is_none());
    }
    #[test]
    fn search_empty_and_catalog_next_link() {
        let result = r#"<div class="search-wrap"><div class="row c-tabs-item__content"><div class="tab-thumb"><a href="/manga/found/"><img data-src="/wp-content/uploads/cover.jpg"></a></div><div class="post-title"><a href="/manga/found/">Found</a></div></div></div>"#;
        let result_page = parse_listing(result, true).unwrap();
        assert_eq!(result_page.entries[0].key(), "found");
        let card = r#"<div class="page-item-detail"><div class="item-thumb"><a href="/manga/example/" title="Example"><img data-src="/wp-content/uploads/cover.jpg"></a></div></div>"#;
        let html = format!(
            "{card}<div class='wp-pagenavi'><a class='nextpostslink' rel='next' href='/manga/page/2/'>Next</a></div>"
        );
        let page = parse_listing(&html, false).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert!(page.has_next_page);
        let html = format!(
            "<body class='search-no-results'>{card}<div class='search-wrap no-results not-found'></div></body>"
        );
        let page = parse_listing(&html, true).unwrap();
        assert!(page.entries.is_empty());
        assert!(!page.has_next_page);
        assert!(parse_listing("<html>Unavailable</html>", true).is_err());
    }
    #[test]
    fn complete_large_list_has_no_preview_limit() {
        let mut html =
            String::from("<div class='listing-chapters_wrap'><ul class='main version-chap'>");
        for number in (0..3400).rev() {
            use std::fmt::Write;
            write!(html, "<li class='wp-manga-chapter'><a href='/manga/example/chapter-{number}/'>Chapter {number}</a></li>").unwrap();
        }
        html.push_str("</ul></div>");
        let (rows, partial) = chapters(&Html::parse_document(&html), None).unwrap();
        assert!(!partial);
        assert_eq!(rows.len(), 3400);
        assert_eq!(rows[0].chapter, Some(0.0));
        assert_eq!(rows[3399].chapter, Some(3399.0));
    }
    #[test]
    fn gallery_chapter_on_media_accounts_opens_with_only_valid_pages() {
        let html = include_str!("../tests/fixtures/wordpress_gallery_chapter.html");
        let pages = reader_pages(html, "/manga/example/chapter-1/").unwrap();
        let urls: Vec<_> = pages
            .iter()
            .map(|page| match &page.content {
                PageContent::Url(url) => url.as_str(),
                _ => panic!("a gallery page must be an image"),
            })
            .collect();
        assert_eq!(
            urls,
            [
                "https://example-account.files.wordpress.com/2020/08/001-15.jpg",
                "https://example-account.files.wordpress.com/2020/08/002-15.jpg",
                "https://second-account.files.wordpress.com/2020/09/003.png",
            ]
        );
        assert_eq!(pages.iter().map(|p| p.index).collect::<Vec<_>>(), [0, 1, 2]);
    }
    #[test]
    fn chapter_with_only_off_site_images_still_fails_clearly() {
        let html = "<div class='reading-content'><img src='https://example-account.files.wordpress.com/2020/08/a.jpg?w=1'>\
                    <img src='https://example-account.files.wordpress.com.evil/2020/08/a.jpg'></div>";
        let error = reader_pages(html, "/manga/example/chapter-1/").unwrap_err();
        assert!(matches!(&error, Error::Html(m) if m.contains("images were not valid")));
    }
    #[test]
    fn media_account_images_keep_a_strict_shape() {
        let accepted = "https://example-account.files.wordpress.com/2020/08/001-15.jpg";
        assert_eq!(
            WordpressImage::parse(accepted).unwrap().fetch_url(),
            "https://example-account.wordpress.com/wp-content/uploads/2020/08/001-15.jpg"
        );
        for rejected in [
            "http://example-account.files.wordpress.com/2020/08/a.jpg",
            "https://files.wordpress.com/2020/08/a.jpg",
            "https://a.b.files.wordpress.com/2020/08/a.jpg",
            "https://-a.files.wordpress.com/2020/08/a.jpg",
            "https://a_b.files.wordpress.com/2020/08/a.jpg",
            "https://user@example-account.files.wordpress.com/2020/08/a.jpg",
            "https://example-account.files.wordpress.com:8443/2020/08/a.jpg",
            "https://example-account.files.wordpress.com.evil/2020/08/a.jpg",
            "https://example-account.wordpress.com/2020/08/a.jpg",
            "https://example-account.files.wordpress.com/2020/08/a.jpg?w=1",
            "https://example-account.files.wordpress.com/2020/08/a.jpg#x",
            "https://example-account.files.wordpress.com/2020/8/a.jpg",
            "https://example-account.files.wordpress.com/2020/08/sub/a.jpg",
            "https://example-account.files.wordpress.com/2020/08/..jpg",
            "https://example-account.files.wordpress.com/2020/08/a..jpg",
            "https://example-account.files.wordpress.com/2020/08/a.php",
            "https://example-account.files.wordpress.com/2020/08/%2e%2e.jpg",
            "https://example-account.files.wordpress.com/wp-content/uploads/a.jpg",
        ] {
            assert!(WordpressImage::parse(rejected).is_none(), "{rejected}");
        }
        // Covers keep the narrower policy.
        assert!(ImageUse::Cover.accept(accepted).is_none());
        assert!(ImageUse::Page.accept(accepted).is_some());
    }
    #[test]
    fn media_account_images_are_served_by_the_plugin_not_natively() {
        let url = "https://example-account.files.wordpress.com/2020/08/001-15.jpg";
        assert!(matches!(
            ManhuaPlus::get_image_request(url),
            Err(Error::Unsupported)
        ));
        assert_eq!(
            image_fetch_url("https://cdn.manhuaplus.com/2026/01/a.jpg").as_deref(),
            Some("https://cdn.manhuaplus.com/2026/01/a.jpg")
        );
    }
    #[test]
    fn native_image_policy_is_fixed_and_rejects_foreign_origins() {
        assert_eq!(ManhuaPlus::get_image_origins().unwrap(), [ORIGIN, CDN]);
        let request =
            ManhuaPlus::get_image_request("https://cdn.manhuaplus.com/2026/01/synthetic.jpg")
                .unwrap();
        let headers = request.headers.unwrap();
        assert_eq!(headers["Referer"], REFERER);
        assert_eq!(headers["User-Agent"], USER_AGENT);
        assert!(
            ManhuaPlus::get_image_request("https://cdn.manhuaplus.com.evil/synthetic.jpg").is_err()
        );
    }
    #[test]
    fn detail_metadata_and_out_of_order_chapters() {
        let html = r#"<div class="post-title"><h1>Example</h1></div>
          <div class="summary_image"><img data-src="/wp-content/uploads/cover.jpg"></div>
          <div class="author-content"><a>Writer</a></div><div class="artist-content"><a>Artist</a></div>
          <div class="description-summary"><div class="summary__content">Synthetic description.</div></div>
          <div class="genres-content"><a>Action</a></div>
          <div class="post-content_item"><div class="summary-heading">Status</div><div class="summary-content">Completed</div></div>
          <div class="listing-chapters_wrap"><ul class="main version-chap">
          <li class="wp-manga-chapter"><a href="/manga/example/chapter-3/">Chapter 3</a></li>
          <li class="wp-manga-chapter"><a href="/manga/example/chapter-1/">Chapter 1</a></li>
          <li class="wp-manga-chapter"><a href="/manga/example/chapter-2/">Chapter 2</a></li></ul></div>"#;
        let m = parse_update(
            manga("/manga/example/", String::new(), None),
            html,
            true,
            true,
            None,
        )
        .unwrap();
        assert_eq!(m.title, "Example");
        assert_eq!(m.authors.unwrap(), ["Writer"]);
        assert_eq!(m.artist.as_deref(), Some("Artist"));
        assert_eq!(m.description.as_deref(), Some("Synthetic description."));
        assert!(matches!(m.status, Status::Completed));
        assert_eq!(
            m.chapters
                .unwrap()
                .iter()
                .map(|c| c.chapter)
                .collect::<Vec<_>>(),
            [Some(1.0), Some(2.0), Some(3.0)]
        );
    }
    #[test]
    fn detail_keeps_paragraphs_artists_and_site_statuses() {
        let html = r#"<h1>Example</h1>
          <div class="artist-content"><a>One</a>, <a>Two</a></div>
          <div class="description-summary"><div class="summary__content"><p>First  line.</p><p> </p><p>Second line.</p></div></div>
          <div class="post-content_item"><div class="summary-heading">Status</div><div class="summary-content">On Hold</div></div>"#;
        let m = parse_update(
            manga("/manga/example/", String::new(), None),
            html,
            true,
            false,
            None,
        )
        .unwrap();
        assert_eq!(m.artist.as_deref(), Some("One, Two"));
        assert_eq!(
            m.description.as_deref(),
            Some("First line.\n\nSecond line.")
        );
        assert!(matches!(m.status, Status::Hiatus));
        let canceled = html.replace("On Hold", "Canceled");
        let m = parse_update(
            manga("/manga/example/", String::new(), None),
            &canceled,
            true,
            false,
            None,
        )
        .unwrap();
        assert!(matches!(m.status, Status::Cancelled));
    }
}
