use super::*;
use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SearchCapabilities,
    SearchSuggestion, SettingsForm,
};
use ito_rs::models::featured::{Featured, FeaturedChip, FeaturedItem, HomeFeatures};
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};

pub fn settings() -> SettingsForm {
    SettingsForm::new(vec![ControlSection::new("chapters", "Chapters").control(
        Control::toggle("show_locked", "Show locked chapters", true).summary("Include coin-locked chapters in chapter lists and home updates. Unlocking requires the Thunder Scans website."),
    )])
}
pub fn show_locked() -> Result<bool> {
    ControlValues::settings(&settings()).toggle("show_locked")
}

fn choices(values: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        values
            .iter()
            .map(|(value, label)| ChoiceOption::new(*value, *label))
            .collect(),
    )
}
const ORDERS: &[(&str, &str)] = &[
    ("title", "A–Z"),
    ("titlereverse", "Z–A"),
    ("update", "Latest updates"),
    ("latest", "Recently added"),
    ("popular", "Popular"),
];
const STATUSES: &[(&str, &str)] = &[
    ("ongoing", "Ongoing"),
    ("completed", "Completed"),
    ("hiatus", "Hiatus"),
];
const TYPES: &[(&str, &str)] = &[
    ("manga", "Manga"),
    ("manhwa", "Manhwa"),
    ("manhua", "Manhua"),
    ("comic", "Comic"),
];
/// Most suggestions returned for one query.
const MAX_SUGGESTIONS: usize = 20;

pub fn capabilities() -> SearchCapabilities {
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE | SearchCapabilities::SUGGESTIONS,
        sort: Some(Control::select(
            "order",
            "Sort",
            choices(ORDERS),
            Some("update".into()),
        )),
        sections: vec![
            ControlSection::new("filters", "Filters")
                .control(Control::select("status", "Status", choices(STATUSES), None))
                .control(Control::select("type", "Type", choices(TYPES), None))
                .control(
                    Control::multi_select(
                        "genres",
                        "Genres",
                        choices(super::genres::GENRES),
                        vec![],
                    )
                    .summary("Filters and sorting apply when the search box is empty."),
                ),
        ],
    }
}
pub fn search_path(query: &str, page: i32, filters: &[FilterItem]) -> Result<String> {
    if page < 1 {
        return Err(Error::Host("Page numbers start at one".into()));
    }
    if !query.trim().is_empty() {
        return Ok(if page == 1 {
            format!("/?s={}", query_encode(query.trim()))
        } else {
            format!("/page/{page}/?s={}", query_encode(query.trim()))
        });
    }
    let values = ControlValues::search(&capabilities(), filters)?;
    let invalid = || Error::Host("Thunder Scans filter is not supported".into());
    let mut path = format!("/comics/?page={page}");
    for (id, allowed) in [("order", ORDERS), ("status", STATUSES), ("type", TYPES)] {
        if let Some(value) = values.select(id)? {
            if !allowed.iter().any(|(choice, _)| *choice == value) {
                return Err(invalid());
            }
            path.push_str(&format!("&{id}={}", query_encode(value)));
        }
    }
    for genre in values.multi_select("genres")? {
        if !super::genres::GENRES.iter().any(|(id, _)| id == genre) {
            return Err(invalid());
        }
        path.push_str(&format!("&genre%5B%5D={genre}"));
    }
    Ok(path)
}
pub fn listing(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}
pub fn listing_path(id: &str, page: i32) -> Result<String> {
    if page < 1 {
        return Err(Error::Host("Page numbers start at one".into()));
    }
    match id {
        "editor" => Ok(if page == 1 {
            "/project/".into()
        } else {
            format!("/project/page/{page}/")
        }),
        "latest-comics" => Ok(format!("/comics/?order=update&page={page}")),
        _ => {
            let genre = id
                .strip_prefix("genre:")
                .filter(|value| super::genres::GENRES.iter().any(|(id, _)| id == value))
                .ok_or(Error::Unsupported)?;
            Ok(format!("/comics/?genre%5B%5D={genre}&page={page}"))
        }
    }
}
pub fn suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
    if query.trim().chars().count() < 2 {
        return Ok(vec![]);
    }
    let mut req = Request::post(format!("{ORIGIN}/wp-admin/admin-ajax.php"));
    req.header("Referer", REFERER)
        .header("Content-Type", "application/x-www-form-urlencoded");
    req.body(
        format!(
            "action=ts_ac_do_search&ts_ac_query={}",
            query_encode(query.trim())
        )
        .as_bytes(),
    );
    let response = req.send()?;
    parse_suggestions(&response_text(response.status, response.body)?, query)
}
fn parse_suggestions(body: &str, query: &str) -> Result<Vec<SearchSuggestion>> {
    let data: serde_json::Value = serde_json::from_str(body)
        .map_err(|_| Error::Host("Thunder Scans search suggestions were malformed".into()))?;
    let rows = data["series"][0]["all"]
        .as_array()
        .ok_or_else(|| Error::Host("Thunder Scans search suggestions were malformed".into()))?;
    let mut seen = std::collections::HashSet::new();
    let needle = query.trim().to_lowercase();
    let mut out = vec![];
    for row in rows {
        if row["post_type"].as_str() == Some("Novel") {
            continue;
        }
        let Some(title) = row["post_title"].as_str() else {
            continue;
        };
        let text = Html::parse_fragment(title)
            .root_element()
            .text()
            .collect::<String>();
        let title = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if title.is_empty()
            || title.len() > 256
            || !title.to_lowercase().contains(&needle)
            || !seen.insert(title.clone())
        {
            continue;
        }
        out.push(SearchSuggestion {
            query: title,
            subtitle: row["post_type"].as_str().map(str::to_owned),
        });
        if out.len() == MAX_SUGGESTIONS {
            break;
        }
    }
    Ok(out)
}

pub fn field(root: &impl QueryNodes, label: &str) -> Result<Option<String>> {
    for node in root.query(".tsinfo .imptdt")? {
        if node.query("h1")?.first().and_then(text).as_deref() == Some(label) {
            return Ok(node.query("i")?.first().and_then(text));
        }
    }
    Ok(None)
}
pub fn details(item: &mut Manga, root: &impl QueryNodes) -> Result<()> {
    if let Some(title) = root.query("h1.entry-title")?.first().and_then(text) {
        item.title = title;
    }
    if let Some(cover) = root
        .query(".thumb img.wp-post-image")?
        .first()
        .and_then(|n| attr(n, "src"))
        .filter(|u| u.starts_with(IMAGE_PREFIX))
    {
        item.cover = Some(cover);
    }
    let mut description = root
        .query(".entry-content-single")?
        .first()
        .map(|node| {
            node.text()
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if let Some(alternative) = root
        .query(".alternative .desktop-titles")?
        .first()
        .and_then(text)
    {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str(&alternative);
    }
    item.description = (!description.is_empty()).then_some(description);
    item.status = field(root, "Status")?
        .as_deref()
        .map(status)
        .unwrap_or(Status::Unknown);
    item.authors = field(root, "Author")?.map(|v| vec![v]);
    item.artist = field(root, "Artist")?;
    let mut tags: Vec<String> = root
        .query(".genres-container a[rel='tag']")?
        .iter()
        .filter_map(text)
        .collect();
    if let Some(format) = field(root, "Type")?
        && !tags.contains(&format)
    {
        tags.push(format);
    }
    item.tags = (!tags.is_empty()).then_some(tags);
    Ok(())
}
fn score(node: &impl QueryNodes) -> Result<Option<f64>> {
    Ok(node
        .query(".numscore")?
        .first()
        .and_then(text)
        .and_then(|s| s.parse().ok()))
}

pub fn home(features: HomeFeatures) -> Result<HomeLayout> {
    let mut req = Request::get(REFERER);
    req.header("Referer", REFERER);
    let response = req.send()?;
    let now = response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("date"))
        .and_then(|(_, v)| http_date(v));
    let html = response_text(response.status, response.body)?;
    let root = document(&html);
    let featured = if features.contains(HomeFeatures::FEATURED) {
        featured_items(featured_slides(&root)?)?
    } else {
        vec![]
    };
    let show_locked = show_locked()?;
    build_home(&root, featured, show_locked, now)
}

struct Slide {
    entry: Manga,
    banner: String,
    url: String,
}

/// Featured items for the hero slides. The first eight slides get detail-page metadata from one
/// batch, and each response is paired with its own slide. The rest keep the home-page metadata,
/// without another network round trip.
fn featured_items(slides: Vec<Slide>) -> Result<Vec<FeaturedItem>> {
    let mut detailed = slides;
    let rest = detailed.split_off(detailed.len().min(8));
    let requests: Vec<_> = detailed
        .iter()
        .map(|slide| {
            let mut r = Request::get(&slide.url);
            r.header("Referer", REFERER);
            r
        })
        .collect();
    let responses = Request::send_all(&requests);
    let mut featured = Vec::with_capacity(detailed.len() + rest.len());
    for (slide, response) in detailed.into_iter().zip(responses) {
        let html = response
            .ok()
            .and_then(|response| response_text(response.status, response.body).ok());
        featured.push(featured_item(slide, html.as_deref())?);
    }
    for slide in rest {
        featured.push(featured_item(slide, None)?);
    }
    Ok(featured)
}

fn featured_item(slide: Slide, detail_html: Option<&str>) -> Result<FeaturedItem> {
    let Slide {
        entry: mut manga,
        banner,
        ..
    } = slide;
    let mut chips = vec![];
    if let Some(html) = detail_html {
        let detail = document(html);
        details(&mut manga, &detail)?;
        if let Some(score) = score(&detail)?
            && let Some(chip) = FeaturedChip::rating(score, 10.0)
        {
            chips.push(chip);
        }
        if let Some(year) = field(&detail, "Released")?.and_then(|s| s.parse().ok()) {
            chips.push(FeaturedChip::year(year));
        }
        if let Some(format) = field(&detail, "Type")? {
            chips.push(FeaturedChip::format(format));
        }
        if let Some(status) = field(&detail, "Status")? {
            chips.push(FeaturedChip::text(status));
        }
        for genre in detail
            .query(".genres-container a[rel='tag']")?
            .iter()
            .filter_map(text)
            .take(2)
        {
            chips.push(FeaturedChip::genre(genre));
        }
    }
    let summary = manga.description.as_deref().map(clamp_summary);
    let mut item = FeaturedItem::new(MediaEntry::Manga(manga)).banner(banner);
    if let Some(summary) = summary {
        item = item.summary(summary);
    }
    for chip in chips {
        item = item.chip(chip);
    }
    Ok(item)
}

/// Hero slides in site order. A series repeated in the carousel is shown once; the SDK rejects
/// duplicate keys for the whole home.
fn featured_slides(root: &impl QueryNodes) -> Result<Vec<Slide>> {
    let mut known = HashMap::new();
    for card in root.query(".bsx")? {
        if let Some(item) = card_manga(&card)? {
            known.entry(item.key.clone()).or_insert(item);
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut slides = vec![];
    for slide in root.query(".slidernew .swiper-slide")?.into_iter().take(20) {
        let Some(anchor) = slide.query("a")?.first().copied() else {
            continue;
        };
        let Some(path) = attr(&anchor, "href")
            .as_deref()
            .and_then(links::series_path)
        else {
            continue;
        };
        let Some(image) = slide.query("img.slider-content")?.first().copied() else {
            continue;
        };
        let Some(title) = attr(&image, "alt")
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        let Some(banner) = attr(&image, "src").filter(|u| u.starts_with(IMAGE_PREFIX)) else {
            continue;
        };
        let key = path
            .trim_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        if !seen.insert(key.clone()) {
            continue;
        }
        let url = format!("{ORIGIN}{path}");
        let entry = known
            .remove(&key)
            .unwrap_or_else(|| manga(key, title, None, url.clone()));
        slides.push(Slide { entry, banner, url });
    }
    Ok(slides)
}
fn clamp_summary(value: &str) -> String {
    let mut end = value.len().min(2048);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}
fn build_home(
    root: &impl QueryNodes,
    featured: Vec<FeaturedItem>,
    show_locked: bool,
    now: Option<f64>,
) -> Result<HomeLayout> {
    let featured_count = featured.len();
    let mut components = vec![];
    if !featured.is_empty() {
        components.push(HomeComponent {
            title: None,
            subtitle: None,
            value: HomeComponentValue::Featured(Featured::new(featured).auto_advance(3.0)),
        });
    }
    for section in root.query(".bixbox")? {
        let Some(title) = section.query(".releases h2")?.first().and_then(text) else {
            continue;
        };
        let (style, target) = match title.as_str() {
            "Popular Today" => (ShelfStyle::Ranked, None),
            "Editor's Pick" => (ShelfStyle::Posters, Some(listing("editor", &title))),
            "Latest Comics" => (ShelfStyle::Updates, Some(listing("latest-comics", &title))),
            _ => continue,
        };
        let mut items = vec![];
        let mut seen = std::collections::HashSet::new();
        for card in section.query(".bsx")? {
            let Some(mut manga) = card_manga(&card)? else {
                continue;
            };
            if !seen.insert(manga.key.clone()) {
                continue;
            }
            manga.status = card
                .query(".status i")?
                .first()
                .and_then(text)
                .as_deref()
                .map(status)
                .unwrap_or(Status::Unknown);
            let mut item = ShelfItem::new(MediaEntry::Manga(manga));
            if matches!(style, ShelfStyle::Ranked) {
                item = item.rank((items.len() + 1) as i32);
            }
            if let Some(score) = score(&card)? {
                item = item.rating(score);
            }
            if matches!(style, ShelfStyle::Updates) {
                let mut chapters = std::collections::HashSet::new();
                for row in card.query(".chapter-list a")? {
                    let Some(href) =
                        attr(&row, "href").filter(|u| links::chapter_path(u).is_some())
                    else {
                        continue;
                    };
                    if !chapters.insert(href) {
                        continue;
                    }
                    let locked = !row.query(".fa-coins")?.is_empty();
                    if locked && !show_locked {
                        continue;
                    }
                    let Some(title) = row.query(".epxs")?.first().and_then(text) else {
                        continue;
                    };
                    let mut update = ShelfUpdate::new().title(&title).locked(locked);
                    if let Some(number) = title
                        .strip_prefix("Chapter")
                        .and_then(|s| s.trim().parse().ok())
                    {
                        update = update.number(number);
                    }
                    if let Some(date) = row
                        .query(".epxdate")?
                        .first()
                        .and_then(text)
                        .as_deref()
                        .and_then(|s| relative_date(s, now))
                    {
                        update = update.date(date);
                    }
                    item = item.update(update);
                }
            }
            items.push(item);
            if items.len() == 24 {
                break;
            }
        }
        if !items.is_empty() {
            let mut shelf = Shelf::new(style, items);
            if let Some(target) = target {
                shelf = shelf.listing(target);
            }
            components.push(HomeComponent {
                title: Some(title),
                subtitle: None,
                value: HomeComponentValue::Shelf(shelf),
            });
        }
    }
    let tiles = super::genres::GENRES
        .iter()
        .filter(|(_, name)| {
            matches!(
                *name,
                "Action"
                    | "Adventure"
                    | "Fantasy"
                    | "Comedy"
                    | "Romance"
                    | "Martial Arts"
                    | "Mystery"
                    | "Horror"
                    | "School Life"
                    | "System"
                    | "Manhwa"
                    | "Manhua"
            )
        })
        .map(|(id, name)| {
            Tile::new(
                *name,
                LinkValue::Listing(listing(&format!("genre:{id}"), name)),
            )
        })
        .collect();
    components.push(HomeComponent {
        title: Some("Genres".into()),
        subtitle: None,
        value: HomeComponentValue::Tiles(tiles),
    });
    let shelves = components
        .iter()
        .filter(|component| matches!(component.value, HomeComponentValue::Shelf(_)))
        .count();
    if shelves == 0 && featured_count == 0 {
        return Err(Error::Host(
            "Thunder Scans home sections were not found".into(),
        ));
    }
    Ok(HomeLayout { components })
}

/// A timestamp the SDK accepts: finite, not negative, and within `MAX_ABS_DATE`. NaN fails the
/// range check.
fn timestamp(value: f64) -> Option<f64> {
    (0.0..=ito_rs::catalog::MAX_ABS_DATE)
        .contains(&value)
        .then_some(value)
}
fn epoch(year: i64, month: i64, day: i64) -> Option<f64> {
    if !(1970..=2200).contains(&year) {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if !(1..=days).contains(&day) {
        return None;
    }
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let y = year - era * 400;
    let m = (month + 9) % 12;
    timestamp(
        ((era * 146097 + y * 365 + y / 4 - y / 100 + (153 * m + 2) / 5 + day - 1 - 719468) * 86400)
            as f64,
    )
}
pub fn date(value: &str) -> Option<f64> {
    let mut parts = value.split_whitespace();
    let month = match parts.next()? {
        "January" => 1,
        "February" => 2,
        "March" => 3,
        "April" => 4,
        "May" => 5,
        "June" => 6,
        "July" => 7,
        "August" => 8,
        "September" => 9,
        "October" => 10,
        "November" => 11,
        "December" => 12,
        _ => return None,
    };
    let day = parts.next()?.trim_end_matches(',').parse().ok()?;
    let year = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    epoch(year, month, day)
}
fn http_date(value: &str) -> Option<f64> {
    let parts: Vec<_> = value.split_whitespace().collect();
    if parts.len() != 6 || parts[5] != "GMT" {
        return None;
    }
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == parts[2])? as i64
        + 1;
    let base = epoch(parts[3].parse().ok()?, month, parts[1].parse().ok()?)?;
    let clock: Vec<u32> = parts[4]
        .split(':')
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    if clock.len() != 3 || clock[0] >= 24 || clock[1] >= 60 || clock[2] >= 60 {
        return None;
    }
    timestamp(
        base + f64::from(clock[0]) * 3600.0 + f64::from(clock[1]) * 60.0 + f64::from(clock[2]),
    )
}
fn relative_date(value: &str, now: Option<f64>) -> Option<f64> {
    if let Some(date) = date(value) {
        return timestamp(date);
    }
    let mut words = value.split_whitespace();
    let count = words.next()?.parse::<u32>().ok()? as f64;
    let seconds = match words.next()?.trim_end_matches('s') {
        "minute" => 60.0,
        "hour" => 3600.0,
        "day" => 86400.0,
        "week" => 604800.0,
        _ => return None,
    };
    timestamp(now? - count * seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_and_relative_home_labels_do_not_fabricate_new_timestamps() {
        assert_eq!(date("November 10, 2026"), Some(1794268800.0));
        assert_eq!(date("February 29, 2025"), None);
        let now = http_date("Tue, 01 Dec 2026 02:31:19 GMT").unwrap();
        assert_eq!(relative_date("1 week", Some(now)), Some(now - 604800.0));
        assert_eq!(relative_date("NEW", Some(now)), None);
        assert_eq!(relative_date("1 hour ago", None), None);
        assert_eq!(relative_date("-3 days", Some(now)), None);
        assert_eq!(date("January 1, 99999999999999"), None);
    }

    #[test]
    fn repeated_hero_slides_are_shown_once_and_untitled_ones_skipped() {
        let slide = |key: &str, alt: &str| {
            format!(
                r#"<div class="swiper-slide"><a href="https://en-thunderscans.com/comics/{key}/"><img class="slider-content" alt="{alt}" src="https://en-thunderscans.com/wp-content/uploads/{key}.webp"></a></div>"#
            )
        };
        let html = format!(
            r#"<div class="slidernew">{}{}{}{}</div>"#,
            slide("a", "A"),
            slide("b", "  "),
            slide("a", "A"),
            slide("c", "C &#8217;s")
        );
        let slides = featured_slides(&document(&html)).unwrap();
        let keys: Vec<_> = slides.iter().map(|s| s.entry.key.as_str()).collect();
        assert_eq!(keys, ["a", "c"]);
        assert_eq!(slides[1].entry.title, "C ’s");
        assert_eq!(slides[0].url, "https://en-thunderscans.com/comics/a/");
    }

    #[test]
    fn featured_slides_come_from_the_hero_carousel_in_site_order() {
        let root = document(include_str!("fixtures/hero.html"));
        let slides = featured_slides(&root).unwrap();
        let keys: Vec<_> = slides.iter().map(|s| s.entry.key.as_str()).collect();
        assert_eq!(keys.len(), 10);
        assert_eq!(
            keys.iter().collect::<std::collections::HashSet<_>>().len(),
            10
        );
        assert_eq!(keys[0], "shadow-slave");
        assert_eq!(slides[0].entry.title, "Shadow Slave");
        assert!(slides.iter().all(|s| s.banner.starts_with(IMAGE_PREFIX)));
    }

    #[test]
    fn search_rejects_unknown_filter_values_and_suggestions_are_capped() {
        let filter = |name: &str, kind: &str, value: &str| FilterItem {
            type_name: kind.into(),
            name: name.into(),
            value: ito_rs::models::FilterValue::String(value.into()),
        };
        assert!(search_path("", 1, &[filter("status", "select", "dropped")]).is_err());
        assert!(search_path("", 1, &[filter("genres", "multi_select", "[\"1\"]")]).is_err());
        let ok = search_path(
            "",
            1,
            &[filter("genres", "multi_select", "[\"29\",\"62\"]")],
        )
        .unwrap();
        assert!(ok.ends_with("&genre%5B%5D=29&genre%5B%5D=62"), "{ok}");
        let rows: Vec<_> = (0..30)
            .map(|i| format!(r#"{{"post_title":"Solo {i}\n\t x","post_type":"Manhwa"}}"#))
            .collect();
        let body = format!(r#"{{"series":[{{"all":[{}]}}]}}"#, rows.join(","));
        let suggestions = parse_suggestions(&body, "solo").unwrap();
        assert_eq!(suggestions.len(), 20);
        assert_eq!(suggestions[0].query, "Solo 0 x");
    }
    #[test]
    fn browse_pagination_and_search_stay_separate() {
        assert_eq!(search_path("shadow", 2, &[]).unwrap(), "/page/2/?s=shadow");
        assert_eq!(
            search_path("", 2, &[]).unwrap(),
            "/comics/?page=2&order=update"
        );
        assert_eq!(
            listing_path("latest-comics", 2).unwrap(),
            "/comics/?order=update&page=2"
        );
        ito_rs::controls::validate_capabilities(&capabilities()).unwrap();
        ito_rs::controls::validate_form(&settings()).unwrap();
    }

    #[test]
    fn observed_home_preserves_ranks_and_paid_recent_chapters() {
        let root = document(include_str!("fixtures/home.html"));
        let home = build_home(&root, vec![], true, Some(1796092279.0)).unwrap();
        ito_rs::catalog::validate_home(&home).unwrap();
        let shelves: Vec<_> = home
            .components
            .iter()
            .filter_map(|c| match &c.value {
                HomeComponentValue::Shelf(shelf) => Some(shelf),
                _ => None,
            })
            .collect();
        assert_eq!(shelves[0].items[0].rank, Some(1));
        assert_eq!(shelves[0].items[0].rating, Some(8.5));
        assert_eq!(shelves[1].listing.as_ref().unwrap().id, "editor");
        let updates = &shelves[2].items[1].updates;
        assert_eq!(updates[0].number, Some(64.0));
        assert!(updates[0].locked);
        assert_eq!(updates[0].date, None, "NEW is not a date");
        assert_eq!(updates[1].number, Some(63.0));
        assert_eq!(updates[1].date, Some(1795487479.0));
        let hidden = build_home(&root, vec![], false, Some(1796092279.0)).unwrap();
        for component in hidden.components {
            if let HomeComponentValue::Shelf(shelf) = component.value {
                assert!(
                    shelf
                        .items
                        .iter()
                        .flat_map(|item| &item.updates)
                        .all(|update| !update.locked)
                );
            }
        }
    }

    #[test]
    fn observed_details_keep_alt_titles_and_full_resolution_cover() {
        let root = document(include_str!("fixtures/details.html"));
        let mut item = manga(
            "shadow-slave".into(),
            "old".into(),
            None,
            format!("{ORIGIN}/comics/shadow-slave/"),
        );
        details(&mut item, &root).unwrap();
        assert_eq!(item.title, "Shadow Slave");
        assert!(
            item.cover
                .as_deref()
                .unwrap()
                .ends_with("1787189142561.webp")
        );
        assert!(
            item.description
                .as_deref()
                .unwrap()
                .contains("섀도우 슬레이브")
        );
        assert!(
            item.description
                .as_deref()
                .unwrap()
                .contains("Nightmare Spell")
        );
        assert_eq!(
            item.tags.as_ref().unwrap(),
            &[
                "Action",
                "Adventure",
                "Apocalypse",
                "Dark Fantasy",
                "Necromancer",
                "System",
                "Manhwa"
            ]
        );
        assert!(
            item.authors.is_none(),
            "Posted By is an uploader, not the author"
        );
        assert!(matches!(item.status, Status::Ongoing));
    }

    #[test]
    fn autocomplete_uses_titles_not_irrelevant_content_matches() {
        let suggestions =
            parse_suggestions(include_str!("fixtures/suggestions.json"), "shadow").unwrap();
        assert_eq!(suggestions.len(), 1);
        assert_eq!(
            suggestions[0].query,
            "Shadow Sovereign: Leveling Up with Monsters"
        );
    }
}
