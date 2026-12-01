//! The home page: the popular-today strip, the latest chapter feed, popularity rankings and
//! browse tiles.
//!
//! The home page and the `/series` page, which names the genre ids the catalog rows carry, go
//! out together. The catalog's own `filter_series` JSON (ordered by popularity, one row per
//! series with its synopsis, rating, release year and type) is a separate request, because the
//! site only accepts that POST on its own. Only the home page is required. Without the genre
//! page the genre tiles are left out; without the catalog JSON the strip loses its synopsis and
//! chips.

use std::collections::{HashMap, HashSet};

use ito_rs::catalog::{
    MAX_ABS_DATE, MAX_CHIP_RATING, MAX_CHIP_TEXT_BYTES, MAX_FEATURED_ITEMS, MAX_SHELF_ITEMS,
    MAX_SHELF_TEXT_BYTES, MAX_SHELF_UPDATE_NUMBER, MAX_SHELF_UPDATE_TITLE_BYTES,
    MAX_SHELF_UPDATES, MAX_TILES,
};
use ito_rs::models::featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem};
use ito_rs::models::manga::Status;
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{
    FilterItem, FilterValue, HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing,
    MediaEntry,
};
use ito_rs::net::{NetResponse, Request};
use ito_rs::{Error, Result};
use scraper::Html;
use serde_json::Value;

use crate::{
    QueryNodes, TYPES, attr, cards, chapter_path, document, form_request, genre_options,
    get_request, image_url, manga, normalize_lines, plain_text, response_text, series_path,
    status_from, text, title_key,
};

/// Body of the popularity-ordered catalog request: every series, most viewed first.
const POPULAR_BODY: &str = "StatusValue=all&TypeValue=all&OrderValue=popular";
/// A summary ends at a word boundary below the SDK's limit, marked with an ellipsis.
const SUMMARY_BYTES: usize = ito_rs::catalog::MAX_SUMMARY_BYTES;
/// Genres shown as chips on a featured item, after its rating, year and type.
const FEATURED_GENRES: usize = 3;
/// Rankings in the order a reader sees them on the site, with the shelf title and whether the
/// shelf has an equivalent see-all listing. Only the all-time ranking is the catalog's own
/// popularity order.
const RANKINGS: &[(&str, &str, Option<&str>)] = &[
    ("weekly", "Popular Weekly", None),
    ("monthly", "Popular Monthly", None),
    ("alltime", "Popular All Time", Some("popular")),
];
/// Order in which rankings compete to stay on the home when they largely repeat one another.
/// The one with a see-all listing comes first, so it is never the one dropped.
const RANKING_PRIORITY: &[usize] = &[2, 0, 1];

fn listing(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}

/// The filters a listing id stands for. `series` is the catalog in the site's default order.
pub(crate) fn listing_filters(id: &str) -> Result<Vec<FilterItem>> {
    let select = |name: &str, value: &str| FilterItem {
        name: name.into(),
        type_name: "select".into(),
        value: FilterValue::String(value.into()),
    };
    match id {
        "series" => Ok(Vec::new()),
        "popular" => Ok(vec![select("order", "popular")]),
        "latest" => Ok(vec![select("order", "update")]),
        _ => {
            if let Some(genre) = id.strip_prefix("genre:") {
                let genres = serde_json::to_string(&[genre]).map_err(|_| Error::Unsupported)?;
                Ok(vec![
                    FilterItem {
                        name: "genre".into(),
                        type_name: "multi_select".into(),
                        value: FilterValue::String(genres),
                    },
                    select("order", "popular"),
                ])
            } else if let Some(kind) = id.strip_prefix("type:")
                && TYPES.iter().any(|(value, _)| *value == kind)
            {
                Ok(vec![select("type", kind), select("order", "popular")])
            } else {
                Err(Error::Unsupported)
            }
        }
    }
}

/// What the catalog JSON says about one series.
#[derive(Debug, Default, Clone, PartialEq)]
struct CatalogRow {
    rating: Option<f64>,
    year: Option<i32>,
    kind: Option<String>,
    status: Option<String>,
    genre_ids: Vec<String>,
    summary: Option<String>,
    author: Option<String>,
    artist: Option<String>,
}

#[derive(Debug, Default)]
struct Catalog {
    /// Rows by normalized title. A title two rows share identifies neither, so it maps to
    /// `None` rather than to a guess.
    by_title: HashMap<String, Option<CatalogRow>>,
    /// How many series carry each genre id.
    genre_counts: HashMap<String, usize>,
}

fn string_field(row: &Value, name: &str) -> Option<String> {
    row.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Emphasis markers the site puts around words in synopses; the plain text keeps the words only.
fn strip_emphasis(text: &str) -> String {
    normalize_lines(&text.replace("**", "").replace("__", ""))
}

fn row(value: &Value) -> CatalogRow {
    let status = string_field(value, "status");
    CatalogRow {
        // A zero rating is the site's "unrated", not a score.
        rating: string_field(value, "rating")
            .and_then(|rating| rating.parse::<f64>().ok())
            .filter(|rating| *rating > 0.0 && *rating <= 10.0),
        year: string_field(value, "released")
            .and_then(|year| year.parse::<i32>().ok())
            .filter(|year| (1800..=2200).contains(year)),
        kind: string_field(value, "type"),
        status,
        genre_ids: string_field(value, "genre_id")
            .map(|ids| {
                ids.split(',')
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        summary: string_field(value, "long_description")
            .map(|html| strip_emphasis(&plain_text(&html)))
            .filter(|summary| !summary.is_empty()),
        author: string_field(value, "author"),
        artist: string_field(value, "artist"),
    }
}

fn catalog(value: &Value) -> Catalog {
    let mut catalog = Catalog::default();
    for item in value.as_array().into_iter().flatten() {
        let Some(title) = item.get("title").and_then(Value::as_str) else {
            continue;
        };
        let row = row(item);
        for id in &row.genre_ids {
            *catalog.genre_counts.entry(id.clone()).or_default() += 1;
        }
        catalog
            .by_title
            .entry(title_key(title))
            .and_modify(|slot| *slot = None)
            .or_insert(Some(row));
    }
    catalog
}

/// Cuts `value` to at most `limit` bytes at a word boundary, marking the cut.
fn clamp_summary(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_owned();
    }
    let budget = limit.saturating_sub('…'.len_utf8());
    let mut end = budget;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &value[..end];
    let cut = cut
        .rfind(char::is_whitespace)
        .map_or(cut, |boundary| &cut[..boundary]);
    format!("{}…", cut.trim_end())
}

fn capitalized(value: &str) -> String {
    let mut chars = value.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn featured_item(
    entry: MediaEntry,
    row: Option<&CatalogRow>,
    genre_names: &HashMap<&str, &str>,
) -> FeaturedItem {
    let MediaEntry::Manga(mut series) = entry else {
        return FeaturedItem::new(entry);
    };
    let mut chips = Vec::new();
    let mut summary = None;
    if let Some(row) = row {
        series.status = status_from(row.status.as_deref().unwrap_or_default());
        series.authors = row.author.clone().map(|author| vec![author]);
        series.artist = row.artist.clone();
        let genres: Vec<String> = row
            .genre_ids
            .iter()
            .filter_map(|id| genre_names.get(id.as_str()).map(|name| (*name).to_owned()))
            .collect();
        series.tags = (!genres.is_empty()).then(|| genres.clone());
        summary = row
            .summary
            .as_deref()
            .map(|summary| clamp_summary(summary, SUMMARY_BYTES));
        chips.extend(
            row.rating
                .and_then(|rating| FeaturedChip::rating(rating, 10.0)),
        );
        chips.extend(row.year.map(FeaturedChip::year));
        chips.extend(
            row.kind
                .as_deref()
                .map(capitalized)
                .filter(|kind| kind.len() <= MAX_CHIP_TEXT_BYTES)
                .map(FeaturedChip::format),
        );
        chips.extend(
            genres
                .into_iter()
                .filter(|genre| genre.len() <= MAX_CHIP_TEXT_BYTES)
                .take(FEATURED_GENRES)
                .map(FeaturedChip::genre),
        );
    }
    let mut item = FeaturedItem::new(MediaEntry::Manga(series))
        // The site files this strip under "Popular Today".
        .badge(FeaturedBadge::new(BadgeKind::Popular));
    if let Some(summary) = summary {
        item = item.summary(summary);
    }
    for chip in chips {
        item = item.chip(chip);
    }
    item
}

fn heading(root: &impl QueryNodes, selector: &str, fallback: &str) -> Result<String> {
    Ok(root
        .query(selector)?
        .first()
        .and_then(text)
        .unwrap_or_else(|| fallback.to_owned()))
}

/// The "Popular Today" strip as a featured carousel. The site does not autoplay it, so it
/// declares no advance interval.
fn featured(
    root: &Html,
    catalog: &Catalog,
    genres: &[(String, String)],
) -> Result<Option<HomeComponent>> {
    let Some(strip) = root.query(".hothome")?.into_iter().next() else {
        return Ok(None);
    };
    let names: HashMap<&str, &str> = genres
        .iter()
        .map(|(id, name)| (id.as_str(), name.as_str()))
        .collect();
    let items: Vec<FeaturedItem> = cards(&strip)?
        .into_iter()
        .take(MAX_FEATURED_ITEMS)
        .map(|entry| {
            let row = match &entry {
                MediaEntry::Manga(series) => catalog
                    .by_title
                    .get(&title_key(&series.title))
                    .and_then(Option::as_ref),
                _ => None,
            };
            featured_item(entry, row, &names)
        })
        .collect();
    if items.is_empty() {
        return Ok(None);
    }
    Ok(Some(HomeComponent {
        title: Some(heading(&strip, ".releases h2", "Popular Today")?),
        subtitle: None,
        value: HomeComponentValue::Featured(Featured::new(items)),
    }))
}

/// The chapter number a chapter URL carries, such as `223.5` in `…-chapter-223.5`.
fn chapter_number(path: &str) -> Option<f64> {
    path.rsplit_once("-chapter-")?
        .1
        .parse::<f64>()
        .ok()
        .filter(|number| (0.0..=MAX_SHELF_UPDATE_NUMBER).contains(number))
}

/// Each chapter's publication time is the suffix of its `relativeTime_<seconds>` element id.
fn chapter_stamp(id: &str) -> Option<f64> {
    id.strip_prefix("relativeTime_")?
        .parse::<f64>()
        .ok()
        .filter(|stamp| stamp.is_finite() && stamp.abs() <= MAX_ABS_DATE)
}

fn latest_updates(root: &Html) -> Result<Option<HomeComponent>> {
    let Some(feed) = root.query(".upslid")?.into_iter().next() else {
        return Ok(None);
    };
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for entry in feed.query(".utao")? {
        let Some(anchor) = entry.query(".imgu a[href*='/series/']")?.into_iter().next() else {
            continue;
        };
        let Some(path) = attr(&anchor, "href").and_then(|href| series_path(&href)) else {
            continue;
        };
        let title = attr(&anchor, "title")
            .or_else(|| entry.query(".luf h4").ok()?.first().and_then(text))
            .unwrap_or_default();
        if title.is_empty() || !seen.insert(path.clone()) {
            continue;
        }
        let cover = anchor
            .query("img")?
            .first()
            .and_then(|img| attr(img, "src"))
            .and_then(|src| image_url(&src));
        let mut series = manga(&path, title, cover);
        series.status = anchor
            .query(".status-ribbon")?
            .first()
            .and_then(text)
            .map_or(Status::Unknown, |status| status_from(&status));
        let mut updates = Vec::new();
        for row in entry.query("ul li")? {
            let Some(link) = row.query("a[href*='/chapter/']")?.into_iter().next() else {
                continue;
            };
            let Some(chapter) = attr(&link, "href").and_then(|href| chapter_path(&href)) else {
                continue;
            };
            let label = text(&link).filter(|label| label.len() <= MAX_SHELF_UPDATE_TITLE_BYTES);
            let number = chapter_number(&chapter);
            let date = row
                .query("span[id^='relativeTime_']")?
                .first()
                .and_then(|node| attr(node, "id"))
                .and_then(|id| chapter_stamp(&id));
            // A row with no usable number, title or date would be an empty update; skip it.
            if number.is_none() && label.is_none() && date.is_none() {
                continue;
            }
            let mut update = ShelfUpdate::new();
            if let Some(number) = number {
                update = update.number(number);
            } else if let Some(label) = label {
                update = update.title(label);
            }
            if let Some(date) = date {
                update = update.date(date);
            }
            updates.push((chapter, update));
        }
        let mut chapters_seen = HashSet::new();
        updates.retain(|(path, _)| chapters_seen.insert(path.clone()));
        // The site lists newest first; the sort keeps that true if it ever stops. Undated
        // chapters sort last and otherwise keep the site's order.
        updates.sort_by(|a, b| {
            b.1.date
                .unwrap_or(f64::NEG_INFINITY)
                .total_cmp(&a.1.date.unwrap_or(f64::NEG_INFINITY))
        });
        let mut item = ShelfItem::new(MediaEntry::Manga(series));
        for (_, update) in updates.into_iter().take(MAX_SHELF_UPDATES) {
            item = item.update(update);
        }
        items.push(item);
        if items.len() == MAX_SHELF_ITEMS {
            break;
        }
    }
    if items.is_empty() {
        return Ok(None);
    }
    Ok(Some(HomeComponent {
        title: Some(heading(&feed, ".releases h2", "Latest Update")?),
        subtitle: None,
        value: HomeComponentValue::Shelf(
            Shelf::new(ShelfStyle::Updates, items).listing(listing("latest", "Latest Update")),
        ),
    }))
}

fn ranking(root: &Html, range: &str) -> Result<Vec<ShelfItem>> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for (index, entry) in root
        .query(&format!(".serieslist.wpop-{range} li"))?
        .into_iter()
        .enumerate()
    {
        let Some(link) = entry
            .query(".leftseries h2 a[href*='/series/']")?
            .into_iter()
            .next()
        else {
            continue;
        };
        let Some(path) = attr(&link, "href").and_then(|href| series_path(&href)) else {
            continue;
        };
        let Some(title) = text(&link) else { continue };
        if !seen.insert(path.clone()) {
            continue;
        }
        let cover = entry
            .query(".imgseries img")?
            .first()
            .and_then(|img| attr(img, "src"))
            .and_then(|src| image_url(&src));
        let mut series = manga(&path, title, cover);
        let mut tags = Vec::new();
        for node in entry.query(".leftseries a[rel='tag']")? {
            if let Some(tag) = text(&node)
                && !tags.contains(&tag)
            {
                tags.push(tag);
            }
        }
        series.tags = (!tags.is_empty()).then_some(tags);
        let rank = entry
            .query(".ctr")?
            .first()
            .and_then(text)
            .and_then(|rank| rank.parse::<i32>().ok())
            .filter(|rank| (1..=999).contains(rank))
            .unwrap_or(index as i32 + 1);
        let mut item = ShelfItem::new(MediaEntry::Manga(series)).rank(rank);
        // The score is out of ten; zero is the site's "unrated".
        if let Some(score) = entry
            .query(".numscore")?
            .first()
            .and_then(text)
            .and_then(|score| score.parse::<f64>().ok())
            .filter(|score| *score > 0.0 && *score <= MAX_CHIP_RATING)
        {
            item = item.rating(score);
        }
        items.push(item);
        if items.len() == MAX_SHELF_ITEMS {
            break;
        }
    }
    Ok(items)
}

fn series_keys(items: &[ShelfItem]) -> HashSet<&str> {
    items.iter().map(|item| item.entry.key()).collect()
}

/// Indexes of the lists to keep, ascending. A list stays unless two thirds or more of it repeats
/// one already kept; lists compete in `priority` order.
fn distinct_lists(lists: &[Vec<ShelfItem>], priority: &[usize]) -> Vec<usize> {
    let mut kept: Vec<usize> = Vec::new();
    for &index in priority {
        let Some(list) = lists.get(index) else {
            continue;
        };
        if list.is_empty() {
            continue;
        }
        let keys = series_keys(list);
        let repeats = kept.iter().any(|&other| {
            let overlap = series_keys(&lists[other]).intersection(&keys).count();
            overlap * 3 >= list.len() * 2
        });
        if !repeats {
            kept.push(index);
        }
    }
    kept.sort_unstable();
    kept
}

fn rankings(root: &Html) -> Result<Vec<HomeComponent>> {
    let lists = RANKINGS
        .iter()
        .map(|(range, ..)| ranking(root, range))
        .collect::<Result<Vec<_>>>()?;
    let kept = distinct_lists(&lists, RANKING_PRIORITY);
    Ok(lists
        .into_iter()
        .enumerate()
        .filter(|(index, _)| kept.contains(index))
        .map(|(index, items)| {
            let (_, title, target) = RANKINGS[index];
            let mut shelf = Shelf::new(ShelfStyle::Ranked, items);
            if let Some(id) = target {
                shelf = shelf.listing(listing(id, title));
            }
            HomeComponent {
                title: Some(title.into()),
                subtitle: None,
                value: HomeComponentValue::Shelf(shelf),
            }
        })
        .collect())
}

fn type_tiles() -> HomeComponent {
    let tiles = TYPES
        .iter()
        .filter(|(value, _)| *value != "all")
        .map(|(value, label)| {
            Tile::new(
                *label,
                LinkValue::Listing(listing(&format!("type:{value}"), label)),
            )
        })
        .collect();
    HomeComponent {
        title: Some("Browse by Type".into()),
        subtitle: None,
        value: HomeComponentValue::Tiles(tiles),
    }
}

/// Whether a name fits a shelf tile's title: one to `MAX_SHELF_TEXT_BYTES` bytes.
fn fits_shelf_text(text: &str) -> bool {
    (1..=MAX_SHELF_TEXT_BYTES).contains(&text.len())
}

/// The genres with the most series first; equally common genres keep the site's order.
fn genre_tiles(catalog: &Catalog, genres: &[(String, String)]) -> Option<HomeComponent> {
    let mut counted: Vec<(&(String, String), usize)> = genres
        .iter()
        .filter_map(|genre| {
            let count = *catalog.genre_counts.get(&genre.0)?;
            (count > 0 && fits_shelf_text(&genre.1)).then_some((genre, count))
        })
        .collect();
    counted.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let tiles: Vec<Tile> = counted
        .into_iter()
        .take(MAX_TILES)
        .map(|((id, name), _)| {
            Tile::new(
                name.as_str(),
                LinkValue::Listing(listing(&format!("genre:{id}"), name)),
            )
        })
        .collect();
    (!tiles.is_empty()).then(|| HomeComponent {
        title: Some("Browse by Genre".into()),
        subtitle: None,
        value: HomeComponentValue::Tiles(tiles),
    })
}

fn build(page: &str, rows: Option<&Value>, genre_page: Option<&str>) -> Result<HomeLayout> {
    let root = document(page);
    let catalog = rows.map(catalog).unwrap_or_default();
    let genres = genre_page
        .map(|html| genre_options(&document(html)))
        .transpose()?
        .unwrap_or_default();
    let mut components = Vec::new();
    components.extend(featured(&root, &catalog, &genres)?);
    components.extend(latest_updates(&root)?);
    components.extend(rankings(&root)?);
    if components.is_empty() {
        return Err(Error::Host(
            "RizzFables home sections were not found".into(),
        ));
    }
    components.push(type_tiles());
    components.extend(genre_tiles(&catalog, &genres));
    Ok(HomeLayout { components })
}

fn body(response: Option<Result<NetResponse>>) -> Result<String> {
    let response = response.ok_or_else(|| Error::Host("RizzFables sent no response".into()))??;
    response_text(response.status, response.body)
}

pub(crate) fn home() -> Result<HomeLayout> {
    let requests = [get_request("/")?, get_request("/series")?];
    let mut responses = Request::send_all(&requests).into_iter();
    let page = body(responses.next())?;
    // The genre page only enriches the home; without it the genre tiles are left out.
    let genre_page = body(responses.next()).ok();
    // Only GET and HEAD batch, so the popularity POST is sent alone. It only enriches the home.
    let rows = form_request("/Index/filter_series", "/series", POPULAR_BODY)
        .send()
        .and_then(|response| response_text(response.status, response.body))
        .ok()
        .and_then(|json| serde_json::from_str::<Value>(&json).ok());
    build(&page, rows.as_ref(), genre_page.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::catalog::validate_home;

    const HOME: &str = include_str!("fixtures/home.html");
    const ROWS: &str = include_str!("fixtures/catalog_rows.json");
    const GENRES: &str = include_str!("fixtures/genres.html");

    fn rows() -> Value {
        serde_json::from_str(ROWS).expect("rows fixture")
    }
    fn layout() -> HomeLayout {
        build(HOME, Some(&rows()), Some(GENRES)).expect("home")
    }
    fn shelf<'a>(home: &'a HomeLayout, title: &str) -> &'a Shelf {
        home.components
            .iter()
            .find_map(|component| match &component.value {
                HomeComponentValue::Shelf(shelf) if component.title.as_deref() == Some(title) => {
                    Some(shelf)
                }
                _ => None,
            })
            .expect("shelf")
    }

    #[test]
    fn the_home_passes_the_sdk_contract() {
        validate_home(&layout()).expect("valid home");
    }

    #[test]
    fn the_popular_today_strip_becomes_featured_with_its_catalog_metadata() {
        let home = layout();
        let HomeComponentValue::Featured(featured) = &home.components[0].value else {
            panic!("featured first");
        };
        assert_eq!(home.components[0].title.as_deref(), Some("Popular Today"));
        assert_eq!(featured.auto_advance, None);
        let keys: Vec<_> = featured.items.iter().map(|item| item.entry.key()).collect();
        assert_eq!(
            keys,
            [
                "series/r2311170-i-became-the-youngest-prince-in-the-novel",
                "series/r2311170-martial-artist-lee-gwak"
            ]
        );
        let prince = &featured.items[0];
        assert!(prince.summary.as_deref().is_some_and(|text| {
            text.starts_with("The novel Chronicles of the Hero of Frosimar")
        }));
        let kinds: Vec<_> = prince
            .chips
            .iter()
            .map(|chip| (chip.kind, chip.number))
            .collect();
        assert_eq!(kinds[0].1, Some(9.8));
        assert_eq!(kinds[1].1, Some(2023.0));
        let texts: Vec<_> = prince
            .chips
            .iter()
            .filter_map(|chip| chip.text.as_deref())
            .collect();
        assert_eq!(texts, ["Manhwa", "Action", "Adventure", "Based On A Novel"]);
        let MediaEntry::Manga(series) = &prince.entry else {
            panic!("manga");
        };
        assert!(matches!(series.status, Status::Hiatus));
        assert_eq!(series.authors.as_deref(), Some(&["묵종".to_owned()][..]));
        // The site's strip has no real landscape art, so no banner is invented.
        assert!(prince.banner.is_none());
    }

    #[test]
    fn the_strip_is_plain_without_catalog_rows_and_does_not_guess() {
        let home = build(HOME, None, None).expect("home without extras");
        let HomeComponentValue::Featured(featured) = &home.components[0].value else {
            panic!("featured first");
        };
        assert!(
            featured
                .items
                .iter()
                .all(|item| item.summary.is_none() && item.chips.is_empty())
        );
        assert!(
            !home
                .components
                .iter()
                .any(|component| { component.title.as_deref() == Some("Browse by Genre") })
        );
        validate_home(&home).expect("valid");
    }

    #[test]
    fn recent_chapters_are_numbered_dated_and_newest_first() {
        let home = layout();
        let updates = shelf(&home, "Latest Update");
        assert_eq!(updates.style, ShelfStyle::Updates);
        assert_eq!(
            updates.listing.as_ref().map(|listing| listing.id.as_str()),
            Some("latest")
        );
        let first = &updates.items[0];
        assert_eq!(first.entry.key(), "series/r2311170-top-tier-providence");
        let numbers: Vec<_> = first.updates.iter().map(|update| update.number).collect();
        assert_eq!(
            numbers,
            [Some(225.0), Some(224.0), Some(223.5), Some(223.0)]
        );
        assert_eq!(first.updates[0].date, Some(1_755_026_637.0));
        assert!(first.updates.iter().all(|update| !update.locked));
        let MediaEntry::Manga(series) = &first.entry else {
            panic!("manga");
        };
        assert!(matches!(series.status, Status::Ongoing));
    }

    #[test]
    fn updates_are_capped_at_four_and_sorted_by_date_even_if_the_site_order_slips() {
        let html = r#"<div class="bixbox upslid"><div class="releases"><h2>Latest Update</h2></div>
        <div class="utao"><div class="imgu"><a href="https://rizzfables.com/series/x" title="X"><img src="/assets/images/x.webp"></a></div>
        <ul>
        <li><a href="https://rizzfables.com/chapter/x-chapter-1">Chapter 1</a><span><span id="relativeTime_100"></span></span></li>
        <li><a href="https://rizzfables.com/chapter/x-chapter-3">Chapter 3</a><span><span id="relativeTime_300"></span></span></li>
        <li><a href="https://rizzfables.com/chapter/x-chapter-2">Chapter 2</a><span><span id="relativeTime_200"></span></span></li>
        <li><a href="https://rizzfables.com/chapter/x-chapter-2">Chapter 2</a><span><span id="relativeTime_200"></span></span></li>
        <li><a href="https://rizzfables.com/chapter/x-chapter-4">Chapter 4</a><span><span id="relativeTime_400"></span></span></li>
        <li><a href="https://rizzfables.com/chapter/x-chapter-5">Chapter 5</a><span><span id="relativeTime_500"></span></span></li>
        </ul></div></div>"#;
        let component = latest_updates(&document(html))
            .expect("feed")
            .expect("shelf");
        let HomeComponentValue::Shelf(shelf) = component.value else {
            panic!("shelf");
        };
        let numbers: Vec<_> = shelf.items[0].updates.iter().map(|u| u.number).collect();
        assert_eq!(numbers, [Some(5.0), Some(4.0), Some(3.0), Some(2.0)]);
    }

    #[test]
    fn rankings_keep_site_ranks_and_scores_and_the_all_time_shelf_has_a_see_all() {
        let home = layout();
        let weekly = shelf(&home, "Popular Weekly");
        assert_eq!(weekly.style, ShelfStyle::Ranked);
        assert!(weekly.listing.is_none());
        assert_eq!(weekly.items[0].rank, Some(1));
        assert_eq!(weekly.items[1].rank, Some(2));
        assert!(
            weekly.items[0]
                .rating
                .is_some_and(|score| score > 0.0 && score <= 10.0)
        );
        let MediaEntry::Manga(top) = &weekly.items[0].entry else {
            panic!("manga");
        };
        assert!(
            top.tags
                .as_ref()
                .is_some_and(|tags| tags.contains(&"Action".to_owned()))
        );
        let all_time = shelf(&home, "Popular All Time");
        assert_eq!(
            all_time.listing.as_ref().map(|listing| listing.id.as_str()),
            Some("popular")
        );
    }

    fn items(keys: &[&str]) -> Vec<ShelfItem> {
        keys.iter()
            .map(|key| {
                ShelfItem::new(MediaEntry::Manga(manga(
                    &format!("/series/{key}"),
                    (*key).into(),
                    None,
                )))
            })
            .collect()
    }

    #[test]
    fn a_ranking_that_repeats_an_earlier_one_is_dropped_but_the_see_all_one_wins_ties() {
        // Monthly repeats nine of ten all-time titles; weekly shares only half of them.
        let weekly = items(&["a", "b", "c", "d", "e", "p", "q", "r", "s", "t"]);
        let monthly = items(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "u"]);
        let all_time = items(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
        let kept = distinct_lists(&[weekly, monthly, all_time], RANKING_PRIORITY);
        assert_eq!(kept, [0, 2]);
        assert_eq!(distinct_lists(&[items(&[]), items(&["a"])], &[0, 1]), [1]);
    }

    #[test]
    fn genre_tiles_lead_with_the_most_common_genres_and_open_filtered_listings() {
        let home = layout();
        let tiles = home
            .components
            .iter()
            .find_map(|component| match &component.value {
                HomeComponentValue::Tiles(tiles)
                    if component.title.as_deref() == Some("Browse by Genre") =>
                {
                    Some(tiles)
                }
                _ => None,
            })
            .expect("genre tiles");
        // Action and Adventure are on every fixture row that names genres.
        let titles: Vec<_> = tiles
            .iter()
            .take(2)
            .map(|tile| tile.title.as_str())
            .collect();
        assert_eq!(titles, ["Action", "Adventure"]);
        let LinkValue::Listing(target) = &tiles[0].value else {
            panic!("listing tile");
        };
        assert_eq!(target.id, "genre:3");
        // A genre no series carries is not offered.
        assert!(!tiles.iter().any(|tile| tile.title == "Abilities"));
    }

    #[test]
    fn listing_ids_become_site_filters() {
        use crate::catalog_filter_body;
        let body = |id: &str| catalog_filter_body(&listing_filters(id).expect("listing"));
        assert_eq!(
            body("series").expect("default"),
            "StatusValue=all&TypeValue=all&OrderValue=all"
        );
        assert_eq!(
            body("popular").expect("popular"),
            "StatusValue=all&TypeValue=all&OrderValue=popular"
        );
        assert_eq!(
            body("latest").expect("latest"),
            "StatusValue=all&TypeValue=all&OrderValue=update"
        );
        assert_eq!(
            body("genre:67").expect("genre"),
            "genres_checked%5B%5D=67&StatusValue=all&TypeValue=all&OrderValue=popular"
        );
        assert_eq!(
            body("type:manhua").expect("type"),
            "StatusValue=all&TypeValue=manhua&OrderValue=popular"
        );
        assert!(listing_filters("type:novel").is_err());
        assert!(listing_filters("bogus").is_err());
        assert!(body("genre:6 7").is_err());
    }

    #[test]
    fn catalog_rows_withhold_ambiguous_titles_and_tolerate_missing_fields() {
        let value = serde_json::json!([
            {"title": "Twin", "rating": "9.1", "genre_id": "3"},
            {"title": "TWIN", "rating": "8.0", "genre_id": "3,5"},
            {"title": "Odd", "rating": "0.0", "released": "20x4", "genre_id": null, "long_description": "<p>Hello&nbsp;<b>there</b></p>"}
        ]);
        let catalog = catalog(&value);
        assert_eq!(catalog.by_title.get("twin"), Some(&None));
        let odd = catalog.by_title["odd"].as_ref().expect("odd");
        assert_eq!(odd.rating, None);
        assert_eq!(odd.year, None);
        assert!(odd.genre_ids.is_empty());
        assert_eq!(odd.summary.as_deref(), Some("Hello there"));
        // Withheld rows still count toward genre popularity.
        assert_eq!(catalog.genre_counts["3"], 2);
        assert_eq!(catalog.genre_counts["5"], 1);
    }

    #[test]
    fn long_summaries_end_on_a_word_within_the_sdk_limit() {
        let long = "word ".repeat(1000);
        let clamped = clamp_summary(&long, SUMMARY_BYTES);
        assert!(clamped.len() <= SUMMARY_BYTES);
        assert!(clamped.ends_with("word…"));
        assert_eq!(clamp_summary("short", SUMMARY_BYTES), "short");
        let wide = "é".repeat(2000);
        assert!(clamp_summary(&wide, SUMMARY_BYTES).len() <= SUMMARY_BYTES);
    }

    #[test]
    fn chapter_numbers_and_stamps_come_from_the_site_markup() {
        assert_eq!(chapter_number("/chapter/x-chapter-223.5"), Some(223.5));
        assert_eq!(chapter_number("/chapter/x-chapter-0"), Some(0.0));
        assert_eq!(chapter_number("/chapter/x-extra"), None);
        assert_eq!(
            chapter_stamp("relativeTime_1755026637"),
            Some(1_755_026_637.0)
        );
        assert_eq!(chapter_stamp("other_1"), None);
    }

    #[test]
    fn a_page_without_any_section_is_an_error_not_an_empty_home() {
        assert!(build("<html><body>nothing</body></html>", None, None).is_err());
    }

    #[test]
    fn out_of_bound_chapter_numbers_and_stamps_are_dropped() {
        assert_eq!(chapter_number("/chapter/x-chapter-1000000"), Some(1_000_000.0));
        assert_eq!(chapter_number("/chapter/x-chapter-1000001"), None);
        assert_eq!(chapter_stamp("relativeTime_100000000000"), Some(100_000_000_000.0));
        assert_eq!(chapter_stamp("relativeTime_100000000001"), None);
    }

    #[test]
    fn synopsis_emphasis_markers_are_removed_from_the_text() {
        assert_eq!(
            strip_emphasis("**Bold** and __soft__ words"),
            "Bold and soft words"
        );
    }

    #[test]
    fn shelf_text_must_fit_the_tile_limit() {
        assert!(!fits_shelf_text(""));
        assert!(fits_shelf_text(&"a".repeat(MAX_SHELF_TEXT_BYTES)));
        assert!(!fits_shelf_text(&"a".repeat(MAX_SHELF_TEXT_BYTES + 1)));
    }
}
