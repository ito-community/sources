use ito_rs::catalog::{
    MAX_ABS_DATE, MAX_ABS_NUMBER, MAX_FEATURED_ITEMS, MAX_SHELF_TEXT_BYTES,
    MAX_SHELF_UPDATE_NUMBER, MAX_SHELF_UPDATE_TITLE_BYTES,
};
use ito_rs::{
    Error, Result,
    controls::{
        ChoiceOption, Control, ControlSection, OptionSource, SearchCapabilities, SearchSuggestion,
        SettingsForm,
    },
    defaults, export_manga_plugin,
    models::{
        CatalogCompleteness, CatalogScope, ChapterCatalog, ContentKind, FilterItem, FilterValue,
        HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry, Page,
        PageContent, Setting, SettingsSchema,
        featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem},
        manga::{Chapter, ContentRating, Manga, PageResult, Status, Viewer},
        shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile},
    },
    net::{NetResponse, Request},
    provider::MangaProvider,
};
use scraper::{ElementRef, Html, Selector};
use std::collections::{HashMap, HashSet};

const BASE_URL: &str = "https://violetmanga.com";
const SHOW_LOCKED: &str = "show_locked";
const ALL_FILTER: &str = "all";
// SDK text limit for suggestion text, choice labels, and choice values.
const MAX_TEXT_BYTES: usize = 256;
const MAX_CHOICE_OPTIONS: usize = 256;
const HERO_ENRICHMENT_LIMIT: usize = 8;

fn select(css: &str) -> Selector {
    Selector::parse(css).expect("static CSS selector")
}

fn text(node: ElementRef<'_>) -> String {
    let mut out = String::new();
    for word in node.text().flat_map(str::split_whitespace) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn first_text(node: ElementRef<'_>, css: &str) -> String {
    node.select(&select(css))
        .next()
        .map(text)
        .unwrap_or_default()
}

fn image(node: ElementRef<'_>) -> Option<String> {
    let img = node.select(&select("img")).next()?;
    img.attr("data-src")
        .or_else(|| img.attr("src"))
        .map(str::to_owned)
}

fn key(url: &str) -> Option<String> {
    let path = url.strip_prefix(BASE_URL)?.trim_matches('/');
    let path = path.strip_prefix("comics/").unwrap_or(path);
    (!path.is_empty() && path.len() <= 512 && !path.contains(['?', '#', '/']))
        .then(|| path.to_owned())
}

fn entry(url: &str, title: String, cover: Option<String>) -> Option<Manga> {
    if title.is_empty() {
        return None;
    }
    Some(Manga {
        key: key(url)?,
        title,
        cover,
        url: Some(url.to_owned()),
        authors: None,
        artist: None,
        description: None,
        tags: None,
        status: Status::Unknown,
        content_rating: ContentRating::Safe,
        nsfw: 0,
        viewer: Viewer::Default,
        chapters: None,
        catalog: None,
    })
}

fn known_status(value: &str) -> Option<Status> {
    match value.to_lowercase().as_str() {
        "ongoing" => Some(Status::Ongoing),
        "completed" => Some(Status::Completed),
        "hiatus" => Some(Status::Hiatus),
        "cancelled" | "dropped" => Some(Status::Cancelled),
        _ => None,
    }
}

fn status(value: &str) -> Status {
    known_status(value).unwrap_or(Status::Unknown)
}

fn card(node: ElementRef<'_>) -> Option<Manga> {
    // Novel cards share the comic template, but do not open in the image reader.
    if first_text(node, ".violet-format").eq_ignore_ascii_case("novel") {
        return None;
    }
    let a = node.select(&select("a[href*='/comics/']")).next()?;
    let title = a
        .attr("title")
        .map(str::to_owned)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| first_text(node, ".tt"));
    let mut manga = entry(a.attr("href")?, title, image(node))?;
    manga.status = status(&first_text(node, ".status i"));
    Some(manga)
}

fn list(html: &str) -> PageResult {
    let doc = Html::parse_document(html);
    let mut seen = HashSet::new();
    let entries = doc
        .select(&select(".postbody .bsx"))
        .filter_map(card)
        .filter(|m| seen.insert(m.key.clone()))
        .collect();
    PageResult {
        entries,
        has_next_page: doc.select(&select("a.next")).next().is_some(),
    }
}

fn encode(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

fn request(url: &str) -> Request {
    let mut request = Request::get(url);
    request
        .header("User-Agent", "Mozilla/5.0")
        .header("Referer", BASE_URL);
    request
}

fn response_text(response: &NetResponse) -> Result<&str> {
    if response.status != 200 {
        return Err(Error::Net(format!(
            "Violet Scans returned HTTP {}",
            response.status
        )));
    }
    std::str::from_utf8(&response.body).map_err(|_| Error::Html("Invalid page encoding".into()))
}

fn show_locked() -> Result<bool> {
    Ok(defaults::get(SHOW_LOCKED)?.as_deref() != Some("false"))
}

fn listing(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}

// Gregorian civil date conversion, returning UTC seconds without a platform clock.
fn civil(year: i64, month: i64, day: i64) -> f64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    (days * 86400) as f64
}

fn month(value: &str) -> Option<i64> {
    [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| value.starts_with(m))
    .map(|n| n as i64 + 1)
}

fn absolute_date(value: &str) -> Option<f64> {
    let parts: Vec<_> = value.split_whitespace().collect();
    if parts.len() != 3 {
        return None;
    }
    Some(civil(
        parts[2].parse().ok()?,
        month(parts[0])?,
        parts[1].trim_end_matches(',').parse().ok()?,
    ))
}

fn server_time(response: &NetResponse) -> Option<f64> {
    let date = response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("date"))?
        .1;
    let parts: Vec<_> = date.split_whitespace().collect();
    if parts.len() != 6 {
        return None;
    }
    let time: Vec<_> = parts[4]
        .split(':')
        .map(str::parse::<i64>)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    if time.len() != 3 {
        return None;
    }
    Some(
        civil(
            parts[3].parse().ok()?,
            month(parts[2])?,
            parts[1].parse().ok()?,
        ) + (time[0] * 3600 + time[1] * 60 + time[2]) as f64,
    )
}

fn months_before(timestamp: f64, months: i64) -> f64 {
    // Relative month labels have calendar precision, not an exact elapsed-second count.
    let z = (timestamp / 86400.0).floor() as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    let target = year * 12 + month - 1 - months;
    let year = target.div_euclid(12);
    let month = target.rem_euclid(12) + 1;
    let following = target + 1;
    let last_day = ((civil(following.div_euclid(12), following.rem_euclid(12) + 1, 1)
        - civil(year, month, 1))
        / 86400.0) as i64;
    civil(year, month, day.min(last_day)) + timestamp.rem_euclid(86400.0)
}

fn date(value: &str, now: Option<f64>) -> Option<f64> {
    if let Some(date) = absolute_date(value) {
        return Some(date);
    }
    let parts: Vec<_> = value.split_whitespace().collect();
    let count: i64 = parts.first()?.parse().ok()?;
    let unit = match parts.get(1)?.trim_end_matches('s') {
        "second" => 1.0,
        "minute" => 60.0,
        "hour" => 3600.0,
        "day" => 86400.0,
        "week" => 604800.0,
        "month" => return Some(months_before(now?, count)),
        _ => return None,
    };
    Some(now? - count as f64 * unit)
}

fn bounded_number(value: f64) -> Option<f64> {
    (value.is_finite() && value.abs() <= MAX_ABS_NUMBER).then_some(value)
}

fn bounded_date(value: Option<f64>) -> Option<f64> {
    value.filter(|date| date.is_finite() && date.abs() <= MAX_ABS_DATE)
}

fn number(title: &str) -> Option<f64> {
    title
        .strip_prefix("Chapter")?
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .and_then(bounded_number)
}

fn details(manga: &mut Manga, doc: &Html) {
    let root = doc.root_element();
    let title = first_text(root, "h1.entry-title");
    if !title.is_empty() {
        manga.title = title;
    }
    if let Some(thumb) = root.select(&select(".thumb")).next() {
        manga.cover = image(thumb);
    }
    let paragraphs: Vec<_> = root
        .select(&select(".entry-content-single p"))
        .map(text)
        .filter(|v| !v.is_empty())
        .collect();
    let mut description = paragraphs.join("\n\n");
    let alternative = first_text(root, ".alternative .desktop-titles");
    if !alternative.is_empty() {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str(&alternative);
    }
    let mut tags: Vec<_> = root.select(&select(".mgen a")).map(text).collect();
    for info in root.select(&select(".tsinfo .imptdt")) {
        let label = first_text(info, "h1");
        let value = first_text(info, "i");
        if value.is_empty() {
            continue;
        }
        match label.as_str() {
            "Status" => {
                if let Some(known) = known_status(&value) {
                    manga.status = known;
                }
            }
            "Author" => manga.authors = Some(vec![value]),
            "Artist" => manga.artist = Some(value),
            "Type" => {
                if !tags.contains(&value) {
                    tags.push(value);
                }
            }
            "Released" | "Serialization" => {
                if !description.is_empty() {
                    description.push_str("\n\n");
                }
                description.push_str(&format!("{label}: {value}"));
            }
            _ => {}
        }
    }
    if !description.is_empty() {
        manga.description = Some(description);
    }
    if !tags.is_empty() {
        manga.tags = Some(tags);
    }
    if let Some(known) = known_status(&first_text(root, ".extra-info .status i")) {
        manga.status = known;
    }
    manga.viewer = Viewer::Webtoon;
}

struct ChapterList {
    chapters: Vec<Chapter>,
    // False when a listed row could not become a chapter, so the list is incomplete.
    complete: bool,
}

fn canonical_url(doc: &Html) -> Option<&str> {
    doc.select(&select("link[rel='canonical']"))
        .next()?
        .attr("href")
        .filter(|url| key(url).is_some())
}

fn chapter_rows(
    doc: &Html,
    visible_locked: bool,
    resolved: &[(String, String)],
) -> Result<ChapterList> {
    // A missing list means unrecognised markup; an empty list is a real empty catalog.
    if doc.select(&select("#chapterlist")).next().is_none() {
        return Err(Error::Html("Chapter list not found".into()));
    }
    let mut seen = HashSet::new();
    let mut list = ChapterList {
        chapters: Vec::new(),
        complete: true,
    };
    for row in doc.select(&select("#chapterlist li")) {
        let Some(a) = row.select(&select("a")).next() else {
            list.complete = false;
            continue;
        };
        let locked = a.attr("data-bs-target") == Some("#lockedChapterModal");
        if locked && !visible_locked {
            continue;
        }
        let Some(url) = a.attr("href").or_else(|| {
            let id = a.attr("data-id")?;
            resolved
                .iter()
                .find(|(post, _)| post == id)
                .map(|(_, url)| url.as_str())
        }) else {
            list.complete = false;
            continue;
        };
        let Some(key) = key(url) else {
            list.complete = false;
            continue;
        };
        if !seen.insert(key.clone()) {
            continue;
        }
        let title = first_text(row, ".chapternum");
        list.chapters.push(Chapter {
            title: (!title.is_empty() && title.len() <= 1024).then_some(title.clone()),
            chapter: row
                .attr("data-num")
                .and_then(|n| n.parse::<f64>().ok())
                .and_then(bounded_number)
                .or_else(|| number(&title)),
            date_updated: bounded_date(absolute_date(&first_text(row, ".chapterdate"))),
            url: Some(url.into()),
            lang: Some("en".into()),
            paywalled: Some(locked),
            ..Chapter::new(key, ContentKind::Images)
        });
    }
    Ok(list)
}

struct Spotlight {
    manga: Manga,
    chips: Vec<FeaturedChip>,
}

fn spotlight(mut manga: Manga, doc: &Html) -> Spotlight {
    details(&mut manga, doc);
    let root = doc.root_element();
    let mut chips = Vec::new();
    if let Ok(score) = first_text(root, ".numscore").parse()
        && let Some(chip) = FeaturedChip::rating(score, 10.0)
    {
        chips.push(chip);
    }
    for info in root.select(&select(".tsinfo .imptdt")) {
        let value = first_text(info, "i");
        match first_text(info, "h1").as_str() {
            "Type" => chips.push(FeaturedChip::format(value)),
            "Released" => {
                if let Ok(year) = value.parse() {
                    chips.push(FeaturedChip::year(year));
                }
            }
            _ => {}
        }
    }
    chips.push(FeaturedChip::text(first_text(
        root,
        ".extra-info .status i",
    )));
    for genre in root.select(&select(".mgen a")).take(2) {
        chips.push(FeaturedChip::genre(text(genre)));
    }
    Spotlight { manga, chips }
}

struct Slide {
    url: String,
    manga: Manga,
    banner: Option<String>,
}

fn slides(doc: &Html) -> Vec<Slide> {
    let mut seen = HashSet::new();
    doc.select(&select(".slidernew .swiper-slide"))
        .filter_map(|slide| {
            let a = slide.select(&select("a")).next()?;
            let url = a.attr("href")?;
            let img = a.select(&select("img")).next()?;
            let manga = entry(url, img.attr("alt")?.into(), None)?;
            seen.insert(manga.key.clone()).then(|| Slide {
                url: url.into(),
                manga,
                banner: image(slide),
            })
        })
        .collect()
}

fn home(doc: &Html, enriched: &[Spotlight], visible_locked: bool, now: Option<f64>) -> HomeLayout {
    let mut components = Vec::new();
    let mut heroes = Vec::new();
    for slide in slides(doc) {
        let spotlight = enriched
            .iter()
            .find(|spotlight| spotlight.manga.url.as_deref() == Some(slide.url.as_str()));
        let manga = spotlight.map_or(&slide.manga, |spotlight| &spotlight.manga);
        if manga
            .tags
            .as_ref()
            .is_some_and(|tags| tags.iter().any(|tag| tag.eq_ignore_ascii_case("novel")))
        {
            continue;
        }
        let mut item = FeaturedItem::new(MediaEntry::Manga(manga.clone()));
        if let Some(banner) = slide.banner {
            item = item.banner(banner);
        }
        if let Some(summary) = &manga.description {
            item = item.summary(
                summary
                    .split("\n\n")
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            );
        }
        if let Some(spotlight) = spotlight {
            for chip in &spotlight.chips {
                item = item.chip(chip.clone());
            }
        }
        heroes.push(item);
        if heroes.len() == MAX_FEATURED_ITEMS {
            break;
        }
    }
    if !heroes.is_empty() {
        components.push(HomeComponent {
            title: Some("Featured".into()),
            subtitle: None,
            value: HomeComponentValue::Featured(Featured::new(heroes).auto_advance(3.0)),
        });
    }
    for (css, title, target, style) in [
        (
            "[data-violet-section='popular-today']",
            "Popular Today",
            "order=popular",
            ShelfStyle::Ranked,
        ),
        (
            "[data-violet-section='new-series']",
            "New Series",
            "order=latest",
            ShelfStyle::Posters,
        ),
        (
            ".violet-latest-comics",
            "Latest Comics",
            "order=update",
            ShelfStyle::Updates,
        ),
        (
            "[data-violet-section='completed-series']",
            "Completed Series",
            "status=completed&order=update",
            ShelfStyle::Posters,
        ),
    ] {
        let Some(section) = doc.select(&select(css)).next() else {
            continue;
        };
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for node in section.select(&select(".bsx")) {
            let Some(manga) = card(node) else {
                continue;
            };
            if !seen.insert(manga.key.clone()) {
                continue;
            }
            let mut item = ShelfItem::new(MediaEntry::Manga(manga));
            if style == ShelfStyle::Ranked {
                item = item.rank(items.len() as i32 + 1);
            }
            if let Ok(score) = first_text(node, ".numscore").parse() {
                item = item.rating(score);
            }
            for chapter in node
                .select(&select(".chapter-list a"))
                .filter(|a| a.select(&select(".epxs")).next().is_some())
            {
                let locked = chapter.select(&select(".fa-coins")).next().is_some();
                if locked && !visible_locked {
                    continue;
                }
                let raw_title = first_text(chapter, ".epxs");
                let title = (!raw_title.is_empty()
                    && raw_title.len() <= MAX_SHELF_UPDATE_TITLE_BYTES)
                    .then_some(raw_title.as_str());
                let update_number =
                    number(&raw_title).filter(|n| (0.0..=MAX_SHELF_UPDATE_NUMBER).contains(n));
                let update_date = bounded_date(date(&first_text(chapter, ".epxdate"), now));
                // The SDK rejects an update without a number, title, or date, so skip it.
                if title.is_none() && update_number.is_none() && update_date.is_none() {
                    continue;
                }
                let mut update = ShelfUpdate::new().locked(locked);
                if let Some(title) = title {
                    update = update.title(title);
                }
                if let Some(n) = update_number {
                    update = update.number(n);
                }
                if let Some(timestamp) = update_date {
                    update = update.date(timestamp);
                }
                item = item.update(update);
            }
            items.push(item);
            if items.len() == 50 {
                break;
            }
        }
        if !items.is_empty() {
            components.push(HomeComponent {
                title: Some(title.into()),
                subtitle: None,
                value: HomeComponentValue::Shelf(
                    Shelf::new(style, items).listing(listing(target, title)),
                ),
            });
        }
    }
    let covers: Vec<_> = doc
        .select(&select(".violet-ep-cover"))
        .filter_map(image)
        .collect();
    let mut seen = HashSet::new();
    let picks: Vec<_> = doc
        .select(&select(".violet-ep-panel"))
        .enumerate()
        .filter_map(|(index, panel)| {
            let a = panel.select(&select(".violet-ep-series-title a")).next()?;
            let mut manga = entry(a.attr("href")?, text(a), covers.get(index).cloned())?;
            if !seen.insert(manga.key.clone()) {
                return None;
            }
            manga.status = status(&first_text(panel, ".violet-ep-badge--status"));
            manga.description = Some(first_text(panel, ".violet-ep-synopsis"));
            let format = first_text(panel, ".violet-ep-badge--type");
            if format.eq_ignore_ascii_case("novel") {
                return None;
            }
            let mut item = FeaturedItem::new(MediaEntry::Manga(manga))
                .summary(first_text(panel, ".violet-ep-synopsis"))
                .badge(FeaturedBadge::new(BadgeKind::Custom).label("Editor Picks"))
                .chip(FeaturedChip::format(format))
                .chip(FeaturedChip::text(first_text(
                    panel,
                    ".violet-ep-badge--status",
                )));
            for genre in panel.select(&select(".violet-ep-genres li")).take(4) {
                item = item.chip(FeaturedChip::genre(text(genre)));
            }
            Some(item)
        })
        .take(MAX_FEATURED_ITEMS)
        .collect();
    if !picks.is_empty() {
        components.push(HomeComponent {
            title: Some("Editor Picks".into()),
            subtitle: None,
            value: HomeComponentValue::Featured(Featured::new(picks)),
        });
    }
    let tiles: Vec<_> = doc
        .select(&select(".violet-genre-tile"))
        .filter_map(|node| {
            let url = node.attr("href")?;
            let path = url.strip_prefix(BASE_URL)?;
            let title = first_text(node, ".violet-genre-tile__label");
            if title.is_empty() || title.len() > MAX_SHELF_TEXT_BYTES {
                return None;
            }
            let mut tile = Tile::new(&title, LinkValue::Listing(listing(path, &title)));
            if let Some(cover) = image(node) {
                tile = tile.image(cover);
            }
            Some(tile)
        })
        .take(40)
        .collect();
    if !tiles.is_empty() {
        components.push(HomeComponent {
            title: Some("Browse by Genre".into()),
            subtitle: None,
            value: HomeComponentValue::Tiles(tiles),
        });
    }
    HomeLayout { components }
}

fn choices(values: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        values
            .iter()
            .map(|(value, label)| ChoiceOption::new(*value, *label))
            .collect(),
    )
}

fn search_url(query: &str, page: i32, filters: &[FilterItem]) -> String {
    let page = page.max(1);
    // The site's WordPress text search is separate from the filterable directory.
    if !query.trim().is_empty() {
        return format!("{BASE_URL}/page/{page}/?s={}", encode(query));
    }
    let mut url = format!("{BASE_URL}/comics/?page={page}");
    for filter in filters {
        if !matches!(filter.name.as_str(), "order" | "status" | "type" | "genre") {
            continue;
        }
        let FilterValue::String(value) = &filter.value else {
            continue;
        };
        // "all" is the UI's no-filter choice, not a value the site accepts.
        if value.as_str() == ALL_FILTER {
            continue;
        }
        if filter.name == "genre" {
            if let Ok(genres) = serde_json::from_str::<Vec<String>>(value) {
                for genre in genres {
                    url.push_str(&format!("&genre%5B%5D={}", encode(&genre)));
                }
            }
        } else {
            url.push_str(&format!("&{}={}", filter.name, encode(value)));
        }
    }
    url
}

fn reader_pages(html: &str) -> Result<Vec<Page>> {
    let config = html
        .split_once("ts_reader.run(")
        .and_then(|(_, rest)| rest.split_once(");").map(|(json, _)| json))
        .ok_or_else(|| {
            Error::NeedsLogin(
                "Chapter images are unavailable; the chapter may require unlocking on Violet Scans"
                    .into(),
            )
        })?;
    let value: serde_json::Value = serde_json::from_str(config)
        .map_err(|_| Error::Html("Invalid chapter image configuration".into()))?;
    let images = value["sources"]
        .as_array()
        .and_then(|sources| {
            sources
                .iter()
                .find_map(|source| source["images"].as_array())
        })
        .ok_or_else(|| Error::Html("Chapter has no image source".into()))?;
    let pages: Vec<_> = images
        .iter()
        .filter_map(|image| image.as_str())
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        .enumerate()
        .map(|(index, url)| Page {
            index: index as i32,
            content: PageContent::Url(url.into()),
            has_description: false,
            description: None,
            headers: None,
        })
        .collect();
    if pages.is_empty() {
        return Err(Error::Html("Chapter has no images".into()));
    }
    Ok(pages)
}

fn suggestions(body: &str) -> Result<Vec<SearchSuggestion>> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|_| Error::Html("Invalid search suggestions".into()))?;
    let groups = value["series"]
        .as_array()
        .ok_or_else(|| Error::Html("Search suggestions have no series".into()))?;
    let mut seen = HashSet::new();
    Ok(groups
        .iter()
        .filter_map(|group| group["all"].as_array())
        .flatten()
        .filter(|record| record["post_type"].as_str() != Some("Novel"))
        .filter_map(|record| {
            let title = record["post_title"].as_str()?;
            let query = text(Html::parse_fragment(title).root_element());
            let subtitle = record["post_type"]
                .as_str()
                .filter(|subtitle| !subtitle.is_empty());
            if query.is_empty()
                || !plain_text(&query)
                || subtitle.is_some_and(|subtitle| !plain_text(subtitle))
                || !seen.insert(query.clone())
            {
                return None;
            }
            Some(SearchSuggestion {
                query,
                subtitle: subtitle.map(str::to_owned),
            })
        })
        .take(10)
        .collect())
}

// Remote text must fit the SDK's display limit and contain no control characters.
fn plain_text(value: &str) -> bool {
    value.len() <= MAX_TEXT_BYTES && !value.chars().any(char::is_control)
}

fn genre_options(doc: &Html) -> Vec<ChoiceOption> {
    // Remote ids only key this lookup; they are never interpolated into a selector.
    let labels: HashMap<&str, String> = doc
        .select(&select("label[for]"))
        .filter_map(|label| Some((label.attr("for")?, text(label))))
        .collect();
    let mut seen = HashSet::new();
    doc.select(&select("input[name='genre[]']"))
        .filter_map(|input| {
            let value = input.attr("value")?;
            let label = labels.get(input.attr("id")?)?;
            (!value.is_empty()
                && !label.is_empty()
                && plain_text(value)
                && plain_text(label)
                && seen.insert(value))
            .then(|| ChoiceOption::new(value, label.as_str()))
        })
        .take(MAX_CHOICE_OPTIONS)
        .collect()
}

fn capabilities(genres: Vec<ChoiceOption>) -> SearchCapabilities {
    let mut filters = ControlSection::new("filters", "Browse filters")
        .control(Control::select(
            "status",
            "Status",
            choices(&[
                (ALL_FILTER, "All"),
                ("ongoing", "Ongoing"),
                ("completed", "Completed"),
                ("hiatus", "Hiatus"),
            ]),
            Some(ALL_FILTER.into()),
        ))
        .control(Control::select(
            "type",
            "Format",
            choices(&[
                (ALL_FILTER, "All comics"),
                ("manga", "Manga"),
                ("manhwa", "Manhwa"),
                ("manhua", "Manhua"),
                ("comic", "Comic"),
            ]),
            Some(ALL_FILTER.into()),
        ));
    // A site without parseable genre inputs offers no empty genre control.
    if !genres.is_empty() {
        filters = filters.control(Control::multi_select(
            "genre",
            "Genres",
            OptionSource::inline(genres),
            vec![],
        ));
    }
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE | SearchCapabilities::SUGGESTIONS,
        sort: Some(Control::select(
            "order",
            "Sort",
            choices(&[
                ("title", "A–Z"),
                ("titlereverse", "Z–A"),
                ("update", "Latest updates"),
                ("latest", "Recently added"),
                ("popular", "Popular"),
            ]),
            Some("update".into()),
        )),
        sections: vec![filters],
    }
}

struct VioletScans;

impl MangaProvider for VioletScans {
    fn get_home() -> Result<HomeLayout> {
        let response = request(BASE_URL).send()?;
        let doc = Html::parse_document(response_text(&response)?);
        let hero_slides = slides(&doc);
        let requests: Vec<_> = hero_slides
            .iter()
            .take(HERO_ENRICHMENT_LIMIT)
            .map(|slide| request(&slide.url))
            .collect();
        let mut enriched = Vec::new();
        for (slide, response) in hero_slides.iter().zip(Request::send_all(&requests)) {
            // Detail pages only add description and chips. A failed page keeps its hero from slide markup.
            if let Ok(response) = response
                && let Ok(body) = response_text(&response)
            {
                enriched.push(spotlight(slide.manga.clone(), &Html::parse_document(body)));
            }
        }
        Ok(home(
            &doc,
            &enriched,
            show_locked()?,
            server_time(&response),
        ))
    }

    fn get_settings() -> Option<SettingsSchema> {
        Some(SettingsSchema {
            settings: vec![Setting::Toggle {
                id: SHOW_LOCKED.into(),
                name: "Show locked chapters".into(),
                summary: Some("Include chapters that require coins on Violet Scans.".into()),
                default_value: true,
            }],
        })
    }

    fn get_settings_form() -> Result<SettingsForm> {
        Ok(SettingsForm::new(vec![
            ControlSection::new("chapters", "Chapters").control(
                Control::toggle(SHOW_LOCKED, "Show locked chapters", true)
                    .summary("Include chapters that require coins on Violet Scans."),
            ),
        ]))
    }

    fn get_search_capabilities() -> Result<SearchCapabilities> {
        let response = request(&format!("{BASE_URL}/comics/")).send()?;
        let doc = Html::parse_document(response_text(&response)?);
        Ok(capabilities(genre_options(&doc)))
    }

    fn get_search_manga_list(
        query: &str,
        page: i32,
        filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        let response = request(&search_url(query, page, &filters)).send()?;
        Ok(list(response_text(&response)?))
    }

    fn get_manga_list(target: Listing, page: i32) -> Result<PageResult> {
        let page = page.max(1);
        let url = if target.id.starts_with("/genres/") && !target.id.contains(['?', '#']) {
            format!("{BASE_URL}{}/page/{page}/", target.id.trim_end_matches('/'))
        } else {
            let params = match target.id.as_str() {
                "order=popular" => "order=popular",
                "order=latest" => "order=latest",
                "status=completed&order=update" => "status=completed&order=update",
                _ => "order=update",
            };
            format!("{BASE_URL}/comics/?page={page}&{params}")
        };
        let response = request(&url).send()?;
        Ok(list(response_text(&response)?))
    }

    fn get_manga_update(
        mut manga: Manga,
        needs_details: bool,
        needs_chapters: bool,
    ) -> Result<Manga> {
        if !needs_details && !needs_chapters {
            return Ok(manga);
        }
        let url = format!("{BASE_URL}/comics/{}/", manga.key);
        let response = request(&url).send()?;
        let doc = Html::parse_document(response_text(&response)?);
        manga.url = Some(url);
        if needs_details {
            details(&mut manga, &doc);
        }
        if needs_chapters {
            let visible_locked = show_locked()?;
            // Locked rows omit href. Resolve WordPress's observed post redirect to the
            // canonical slug, so unlocking later cannot change a chapter's identity.
            let ids: Vec<_> = if visible_locked {
                doc.select(&select(
                    "#chapterlist a[data-bs-target='#lockedChapterModal']",
                ))
                .filter_map(|a| a.attr("data-id"))
                .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                .collect()
            } else {
                vec![]
            };
            let requests: Vec<_> = ids
                .iter()
                .map(|id| request(&format!("{BASE_URL}/?p={id}")))
                .collect();
            let mut resolved: Vec<(String, String)> = Vec::new();
            for (id, response) in ids.into_iter().zip(Request::send_all(&requests)) {
                // One failed lookup leaves only its locked row unresolved; chapter_rows marks the list partial.
                let Ok(response) = response else {
                    continue;
                };
                let Ok(body) = response_text(&response) else {
                    continue;
                };
                let locked_doc = Html::parse_document(body);
                if let Some(canonical) = canonical_url(&locked_doc) {
                    resolved.push((id.into(), canonical.into()));
                }
            }
            let list = chapter_rows(&doc, visible_locked, &resolved)?;
            manga.chapters = Some(list.chapters);
            manga.catalog = Some(ChapterCatalog {
                scope: CatalogScope::Visible,
                completeness: if list.complete {
                    CatalogCompleteness::Complete
                } else {
                    CatalogCompleteness::Partial
                },
            });
        }
        Ok(manga)
    }

    fn get_search_suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
        if query.trim().is_empty() {
            return Ok(vec![]);
        }
        let mut request = Request::post(format!("{BASE_URL}/wp-admin/admin-ajax.php"));
        request
            .header("User-Agent", "Mozilla/5.0")
            .header("Referer", BASE_URL)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(format!("action=ts_ac_do_search&ts_ac_query={}", encode(query)).as_bytes());
        let response = request.send()?;
        suggestions(response_text(&response)?)
    }

    fn get_page_list(_manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
        let response = request(&format!("{BASE_URL}/{}/", chapter.key)).send()?;
        reader_pages(response_text(&response)?)
    }
}

export_manga_plugin!(VioletScans);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn details_keep_full_cover_synopsis_and_real_metadata() {
        let doc = Html::parse_document(include_str!("../fixtures/details.html"));
        let manga = entry(
            &format!("{BASE_URL}/comics/a-wicked-husband/"),
            "A Wicked Husband".into(),
            None,
        )
        .unwrap();
        let spotlight = spotlight(manga, &doc);
        let manga = &spotlight.manga;
        assert_eq!(manga.authors, None, "Posted By is not the series author");
        assert!(
            manga
                .cover
                .as_deref()
                .unwrap()
                .ends_with("1786742241375.jpg")
        );
        let summary = manga.description.as_deref().unwrap();
        assert!(summary.contains("After three years of service"));
        assert!(summary.contains("악인 남편"));
        assert!(summary.contains("Released: 2025"));
        assert!(summary.contains("Serialization: Ridibooks"));
        assert!(!summary.contains("<p>"));
        assert!(
            manga
                .tags
                .as_ref()
                .unwrap()
                .iter()
                .any(|tag| tag == "Manhwa")
        );
        assert!(spotlight.chips.iter().any(|chip| chip.number == Some(9.0)));
        assert!(
            spotlight
                .chips
                .iter()
                .any(|chip| chip.number == Some(2025.0))
        );
        assert!(
            spotlight
                .chips
                .iter()
                .any(|chip| chip.text.as_deref() == Some("Ongoing"))
        );
    }

    #[test]
    fn autocomplete_decodes_observed_wordpress_entities() {
        let entries = suggestions(include_str!("../fixtures/suggestions.json")).unwrap();
        assert_eq!(
            entries[0].query,
            "Now It's Your Turn to Cry Until I Find Happiness"
        );
        assert_eq!(
            entries[1].query,
            "I'll Get Back at My Ex-Husband Through the Ultimate Marriage"
        );
        assert_eq!(entries[0].subtitle.as_deref(), Some("Manhwa"));
        assert!(suggestions("not JSON").is_err());
    }

    #[test]
    fn home_updates_keep_source_order_and_hide_only_locked_chapters() {
        let doc = Html::parse_document(include_str!("../fixtures/home.html"));
        let layout = home(&doc, &[], true, Some(2_000_000.0));
        assert!(ito_rs::catalog::validate_home(&layout).is_ok());
        let HomeComponentValue::Shelf(popular) = &layout.components[0].value else {
            panic!("popular shelf missing");
        };
        assert_eq!(popular.items[0].rank, Some(1));
        assert_eq!(popular.items[0].rating, Some(9.0));
        let HomeComponentValue::Shelf(updates) = &layout.components[2].value else {
            panic!("updates missing");
        };
        assert_eq!(
            updates.items[0]
                .updates
                .iter()
                .map(|u| u.number)
                .collect::<Vec<_>>(),
            [Some(17.0), Some(16.0), Some(15.0)]
        );
        assert!(updates.items[0].updates[0].locked);
        assert_eq!(updates.items[0].updates[0].date, None);
        assert_eq!(updates.items[0].updates[1].date, Some(1_395_200.0));
        assert!(updates.listing.is_some());
        let hidden = home(&doc, &[], false, Some(2_000_000.0));
        let HomeComponentValue::Shelf(updates) = &hidden.components[2].value else {
            panic!("updates missing");
        };
        assert_eq!(updates.items[0].updates.len(), 1);
        assert_eq!(updates.items[0].updates[0].number, Some(15.0));
        let HomeComponentValue::Tiles(tiles) = &hidden.components[5].value else {
            panic!("genres missing");
        };
        assert!(
            matches!(&tiles[0].value, LinkValue::Listing(target) if target.id == "/genres/romance/")
        );
    }

    #[test]
    fn observed_chapter_numbers_dates_and_locked_identity() {
        let doc = Html::parse_document(include_str!("../fixtures/chapters.html"));
        let canonical =
            format!("{BASE_URL}/the-villainess-who-bound-the-black-wolf-prince-chapter-17/");
        let resolved = vec![("446474".into(), canonical.clone())];
        let list = chapter_rows(&doc, true, &resolved).unwrap();
        assert!(list.complete);
        let chapters = list.chapters;
        assert_eq!(chapters.len(), 2);
        assert_eq!(
            chapters[0].key,
            "the-villainess-who-bound-the-black-wolf-prince-chapter-17"
        );
        assert_eq!(chapters[0].chapter, Some(17.0));
        assert_eq!(chapters[0].paywalled, Some(true));
        assert_eq!(chapters[0].date_updated, Some(civil(2026, 11, 30)));
        assert_eq!(
            chapter_rows(&doc, false, &resolved).unwrap().chapters[0].chapter,
            Some(15.0)
        );
        assert!(ito_rs::catalog::validate_chapters(&chapters).is_ok());
        let unlocked = Html::parse_document(&include_str!("../fixtures/chapters.html").replace(
            "data-bs-target=\"#lockedChapterModal\" data-id=\"446474\"",
            &format!("href=\"{canonical}\""),
        ));
        assert_eq!(
            chapter_rows(&unlocked, true, &[]).unwrap().chapters[0].key,
            chapters[0].key
        );
    }

    #[test]
    fn relative_dates_do_not_invent_dates_for_new_badges() {
        assert_eq!(date("7 days", Some(1_000_000.0)), Some(395_200.0));
        assert_eq!(date("2 weeks", Some(2_000_000.0)), Some(790_400.0));
        assert_eq!(
            date("4 months", Some(civil(2026, 12, 1))),
            Some(civil(2026, 8, 1))
        );
        assert_eq!(
            date("1 month ago", Some(civil(2026, 3, 31))),
            Some(civil(2026, 2, 28))
        );
        assert_eq!(date("NEW", Some(2_000_000.0)), None);
        assert_eq!(absolute_date("January 1, 1970"), Some(0.0));
    }

    #[test]
    fn reader_json_preserves_escaped_image_urls_and_rejects_paywall() {
        let pages = reader_pages(r#"<script>ts_reader.run({"sources":[{"images":["https:\/\/violetmanga.com\/wp-content\/uploads\/manga\/56bdd386f760c4e091579414b57c04fd\/0001_4c6cafa2.webp"]}]});</script>"#).unwrap();
        assert!(
            matches!(&pages[0].content, PageContent::Url(url) if url.ends_with("/0001_4c6cafa2.webp"))
        );
        assert!(reader_pages("<div id='lockedChapterModal'></div>").is_err());
    }

    #[test]
    fn search_keeps_text_pagination_separate_from_browse_filters() {
        let filters = vec![FilterItem {
            type_name: "select".into(),
            name: "status".into(),
            value: FilterValue::String("completed".into()),
        }];
        assert_eq!(
            search_url("husband", 2, &filters),
            format!("{BASE_URL}/page/2/?s=husband")
        );
        assert!(search_url("", 2, &filters).ends_with("?page=2&status=completed"));
        assert_eq!(encode("왕 & queen"), "%EC%99%95+%26+queen");
    }

    #[test]
    fn genre_options_and_capabilities_validate_with_fixture_and_empty_genres() {
        use ito_rs::controls::validate_capabilities;
        let doc = Html::parse_document(include_str!("../fixtures/genres.html"));
        assert_eq!(genre_options(&doc).len(), 3);
        assert!(validate_capabilities(&capabilities(genre_options(&doc))).is_ok());
        assert!(validate_capabilities(&capabilities(vec![])).is_ok());
    }

    #[test]
    fn genre_labels_match_by_for_attribute_and_skip_empty_values() {
        let doc = Html::parse_document(
            r#"<input type="checkbox" id='x"]' name="genre[]" value="7"><label for='x"]'>Odd</label><input type="checkbox" id="e" name="genre[]" value=""><label for="e">Empty</label>"#,
        );
        assert_eq!(genre_options(&doc).len(), 1);
    }

    #[test]
    fn hero_slides_dedupe_and_cap_at_featured_limit() {
        let doc = Html::parse_document(include_str!("../fixtures/hero.html"));
        let keys: Vec<_> = slides(&doc)
            .into_iter()
            .map(|slide| slide.manga.key)
            .collect();
        assert_eq!(
            keys,
            [
                "a-wicked-husband",
                "i-underestimated-my-oshis-attachment",
                "the-simp-villainess-is-getting-a-divorce",
            ]
        );
        let many: String = (0..25)
            .map(|i| format!(r#"<div class="swiper-slide"><a href="{BASE_URL}/comics/series-{i}/"><img alt="Series {i}"></a></div>"#))
            .collect();
        let doc = Html::parse_document(&format!(r#"<div class="slidernew">{many}</div>"#));
        let layout = home(&doc, &[], true, None);
        let HomeComponentValue::Featured(featured) = &layout.components[0].value else {
            panic!("featured missing");
        };
        assert_eq!(featured.items.len(), MAX_FEATURED_ITEMS);
    }

    #[test]
    fn canonical_url_resolves_post_redirect_to_chapter_key() {
        let doc = Html::parse_document(include_str!("../fixtures/canonical.html"));
        let url = canonical_url(&doc).unwrap();
        assert_eq!(
            key(url).as_deref(),
            Some("the-villainess-who-bound-the-black-wolf-prince-chapter-17")
        );
    }

    #[test]
    fn chapter_list_reports_missing_markup_and_partial_rows() {
        assert!(chapter_rows(&Html::parse_document("<div></div>"), true, &[]).is_err());
        let empty = chapter_rows(
            &Html::parse_document("<div id='chapterlist'></div>"),
            true,
            &[],
        )
        .unwrap();
        assert!(empty.chapters.is_empty() && empty.complete);
        let partial = Html::parse_document(
            r#"<div id="chapterlist"><ul>
            <li data-num="1e300"><a href="https://violetmanga.com/x-chapter-3/"><span class="chapternum">Chapter 3</span></a></li>
            <li><span class="chapternum">Chapter 4</span></li>
            </ul></div>"#,
        );
        let list = chapter_rows(&partial, true, &[]).unwrap();
        assert_eq!(list.chapters.len(), 1);
        assert_eq!(list.chapters[0].chapter, Some(3.0));
        assert!(!list.complete);
    }

    #[test]
    fn out_of_bound_numbers_and_dates_are_dropped() {
        assert_eq!(number("Chapter 1e300"), None);
        assert_eq!(number("Chapter 12"), Some(12.0));
        assert_eq!(bounded_date(Some(f64::NAN)), None);
        assert_eq!(bounded_date(Some(2e11)), None);
        assert_eq!(
            bounded_date(Some(civil(2026, 11, 30))),
            Some(civil(2026, 11, 30))
        );
    }

    #[test]
    fn unknown_status_text_keeps_the_default() {
        assert!(matches!(status("Mystery"), Status::Unknown));
        assert!(matches!(known_status("Hiatus"), Some(Status::Hiatus)));
    }

    #[test]
    fn suggestions_drop_only_oversized_or_control_character_records() {
        let long = "x".repeat(300);
        let json = format!(
            r#"{{"series":[{{"all":[{{"post_title":"{long}"}},{{"post_title":"Kept","post_type":"Manhwa"}},{{"post_title":"No subtitle","post_type":""}},{{"post_title":"Bad\u0001"}}]}}]}}"#
        );
        let entries = suggestions(&json).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].query, "Kept");
        assert_eq!(entries[1].subtitle, None);
    }
    #[test]
    fn home_sections_parse_from_trimmed_fixture_and_failed_hero_keeps_banner() {
        let doc = Html::parse_document(include_str!("../fixtures/home.html"));
        let layout = home(&doc, &[], true, None);
        for expected in ["New Series", "Completed Series", "Editor Picks"] {
            assert!(
                layout
                    .components
                    .iter()
                    .any(|component| { component.title.as_deref() == Some(expected) }),
                "missing {expected} section"
            );
        }
        let hero = Html::parse_document(include_str!("../fixtures/hero.html"));
        let layout = home(&hero, &[], true, None);
        let HomeComponentValue::Featured(featured) = &layout.components[0].value else {
            panic!("featured missing");
        };
        let MediaEntry::Manga(manga) = &featured.items[0].entry else {
            panic!("hero manga missing");
        };
        assert!(manga.cover.is_none());
        assert!(featured.items[0].banner.is_some());
    }
}
