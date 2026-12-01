//! Home carousel, curated shelves, recent releases and genre shortcuts from Next.js page data.

use std::collections::{HashMap, HashSet};

use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry, MediaKind,
    MediaPageResult,
    featured::{Featured, FeaturedChip, FeaturedItem},
    shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile},
};
use ito_rs::{Error, Result};
use serde_json::Value;

use crate::{CatalogEntry, Fetched};

type Identity = (MediaKind, String);
type Details = HashMap<Identity, (Value, Option<f64>)>;

/// Latest Novels cards shown on the home page; only these need detail requests, so every shown
/// card has verified lock state. The site itself renders fewer.
const NOVEL_CARDS: usize = 12;

fn identity(entry: &CatalogEntry) -> Identity {
    (entry.kind, entry.manga.key.clone())
}
fn listing_target(id: &str, title: &str) -> Listing {
    Listing {
        id: id.into(),
        name: title.into(),
        kind: 0,
    }
}
fn component(title: &str, value: HomeComponentValue) -> HomeComponent {
    HomeComponent {
        title: Some(title.into()),
        subtitle: None,
        value,
    }
}
fn block<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data.get(key)
        .and_then(|v| v.get("blocks"))
        .and_then(Value::as_array)
        .and_then(|b| b.first())
        .and_then(|b| b.get("series"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}
fn carousel_identity(item: &Value) -> Option<Identity> {
    for (field, kind) in [
        ("series_id", MediaKind::Manga),
        ("novel_id", MediaKind::Novel),
    ] {
        if let Some(id) = item.get(field).and_then(Value::as_i64).filter(|id| *id > 0) {
            return Some((kind, id.to_string()));
        }
    }
    None
}
fn detail_item(data: &Value, kind: MediaKind) -> Option<&Value> {
    data.get(if kind == MediaKind::Novel {
        "novels"
    } else {
        "series"
    })
}
fn build_id(document: &Value) -> Option<&str> {
    document.get("buildId").and_then(Value::as_str).filter(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    })
}

/// Home and catalog are fetched together. Only novel release cards need extra detail requests:
/// their home DTOs omit prices and rolling-access policies. Heroes use the catalog's observed
/// summaries and metadata, leaving their full descriptions to the details screen.
pub fn home() -> Result<HomeLayout> {
    let mut pages = crate::fetch_all(&["/".into(), "/browse".into()]).into_iter();
    let front = pages.next().ok_or_else(crate::malformed)??;
    let browse = pages.next().ok_or_else(crate::malformed)??;
    let document = crate::embedded::document(&front.body)?;
    let data = document
        .pointer("/props/pageProps")
        .ok_or_else(crate::malformed)?;
    let catalog = crate::parse_catalog(&crate::next_data(&browse.body)?)?;
    let details = enrich(&document, data);
    build_home(data, &catalog, &details, crate::settings::show_locked()?)
}

fn novel_detail_ids(data: &Value) -> Vec<Identity> {
    let mut seen = HashSet::new();
    block(data, "latestNovels")
        .iter()
        .take(NOVEL_CARDS)
        .filter_map(|item| crate::parse_entry(item).ok())
        .filter(|entry| entry.kind == MediaKind::Novel)
        .map(|entry| identity(&entry))
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

fn enrich(document: &Value, data: &Value) -> Details {
    let Some(build) = build_id(document) else {
        return HashMap::new();
    };
    let ids = novel_detail_ids(data);
    let paths: Vec<_> = ids
        .iter()
        .map(|(kind, id)| format!("/_next/data/{build}/{}/{id}.json", crate::route(*kind)))
        .collect();
    ids.into_iter()
        .zip(crate::fetch_all(&paths))
        .filter_map(|(id, page)| {
            let Fetched { body, server_time } = page.ok()?;
            let mut document: Value = serde_json::from_str(&body).ok()?;
            let data = document.get_mut("pageProps")?.take();
            // Never attach a response to the wrong series after a redirect or malformed response.
            let entry = crate::parse_entry(detail_item(&data, id.0)?).ok()?;
            (identity(&entry) == id).then_some((id, (data, server_time)))
        })
        .collect()
}

fn resolved(item: &Value, catalog: &[CatalogEntry]) -> Result<CatalogEntry> {
    let parsed = crate::parse_entry(item)?;
    Ok(catalog
        .iter()
        .find(|e| e.kind == parsed.kind && e.manga.key == parsed.manga.key)
        .cloned()
        .unwrap_or(parsed))
}

fn excerpt(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.len() <= 2048 {
        return text;
    }
    let mut end = 2045;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", text[..end].trim_end())
}

fn featured(data: &Value, catalog: &[CatalogEntry]) -> Option<HomeComponent> {
    let mut seen = HashSet::new();
    let items: Vec<_> = data
        .get("carousel")
        .and_then(Value::as_array)?
        .iter()
        .take(20)
        .filter_map(|slide| {
            let id = carousel_identity(slide)?;
            if !seen.insert(id.clone()) {
                return None;
            }
            let entry = catalog.iter().find(|e| identity(e) == id)?;
            let mut hero = FeaturedItem::new(crate::to_media(entry.manga.clone(), entry.kind));
            if let Some(name) = slide
                .get("image")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let url = if name.starts_with("https://") {
                    name.to_string()
                } else {
                    format!("{}/uploads/images/carousel/{name}", crate::IMAGE_ORIGIN)
                };
                if let Some(url) = crate::image_url(&url) {
                    hero = hero.banner(url);
                }
            }
            if let Some(text) = entry.manga.description.as_deref() {
                hero = hero.summary(excerpt(text));
            }
            if let Some(year) = entry.year.and_then(|y| i32::try_from(y).ok()) {
                hero = hero.chip(FeaturedChip::year(year));
            }
            hero = hero.chip(FeaturedChip::format(entry.media_type.as_str()));
            for genre in slide
                .get("categories")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                hero = hero.chip(FeaturedChip::genre(genre));
            }
            Some(hero)
        })
        .collect();
    (!items.is_empty()).then(|| {
        component(
            "Featured",
            HomeComponentValue::Featured(
                // The site's hero uses Embla Autoplay at 5 seconds, with looping enabled.
                Featured::new(items).auto_advance(5.0),
            ),
        )
    })
}

fn recent_updates(
    item: &Value,
    kind: MediaKind,
    detail: Option<&(Value, Option<f64>)>,
    show_locked: bool,
) -> Vec<ShelfUpdate> {
    let values = item
        .get("chapters")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let novel = kind == MediaKind::Novel;
    let series = detail.and_then(|(data, _)| data.get("novels"));
    let all = detail
        .and_then(|(data, _)| data.get("chapters"))
        .and_then(Value::as_array);
    // Novel DTOs on the home page omit prices, so without a matched detail DTO their access
    // state is unknown and no update is shown.
    if novel && (series.is_none() || all.is_none()) {
        return Vec::new();
    }
    let rolling = series
        .zip(all)
        .map(|(series, chapters)| crate::access::rolling_locked_numbers(series, chapters))
        .unwrap_or_default();
    let now = detail.and_then(|(_, time)| *time);
    let mut seen = HashSet::new();
    let mut values: Vec<&Value> = values
        .iter()
        .filter(|c| {
            c.get("token")
                .and_then(Value::as_str)
                .is_some_and(|token| seen.insert(token))
        })
        .collect();
    // Timestamps are the site's upload timestamps, not a relative-age estimate.
    values.sort_by(|a, b| {
        b.get("release_date")
            .and_then(crate::numeric)
            .unwrap_or_default()
            .total_cmp(
                &a.get("release_date")
                    .and_then(crate::numeric)
                    .unwrap_or_default(),
            )
            .then_with(|| {
                b.get("chapter")
                    .and_then(crate::numeric)
                    .unwrap_or_default()
                    .total_cmp(
                        &a.get("chapter")
                            .and_then(crate::numeric)
                            .unwrap_or_default(),
                    )
            })
    });
    values
        .into_iter()
        .filter_map(|chapter| {
            // Comics carry no prices or access policy. For novels, match the token to the full
            // detail DTO; an unmatched chapter or unknown state (no server clock) is dropped
            // rather than presented as free.
            let locked = if novel {
                let dto = all?
                    .iter()
                    .find(|c| c.get("token") == chapter.get("token"))?;
                crate::access::chapter_locked(dto, &rolling, now)?
            } else {
                false
            };
            if locked && !show_locked {
                return None;
            }
            let mut update = ShelfUpdate::new().locked(locked);
            if let Some(number) = chapter.get("chapter").and_then(crate::numeric) {
                update = update.number(number);
            }
            if let Some(title) = crate::string(chapter, "title") {
                update = update.title(title);
            }
            if let Some(date) = chapter.get("release_date").and_then(crate::numeric) {
                update = update.date(date);
            }
            (update.number.is_some() || update.title.is_some() || update.date.is_some())
                .then_some(update)
        })
        .take(4)
        .collect()
}

fn shelf(
    data: &Value,
    key: &str,
    catalog: &[CatalogEntry],
    details: &Details,
    show_locked: bool,
) -> Result<Option<HomeComponent>> {
    let (field, title, style, target) = match key {
        "novels" => ("novels", "Novels", ShelfStyle::Posters, Some("novels")),
        "popular" => (
            "popularEntries",
            "Popular",
            ShelfStyle::Ranked,
            Some("popular"),
        ),
        "staff_picks" => ("staffPicks", "Staff Picks", ShelfStyle::Posters, None),
        "latest_series" => (
            "latestEntries",
            "Latest",
            ShelfStyle::Updates,
            Some("latest"),
        ),
        "latest_novels" => (
            "latestNovels",
            "Latest Novels",
            ShelfStyle::Updates,
            Some("latest-novels"),
        ),
        _ => return Ok(None),
    };
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    if key == "popular" {
        // `popularityRank` is the site's Browse/Popular ordering, not a rating or like count.
        let mut ranked: Vec<_> = catalog
            .iter()
            .filter(|e| e.popularity_rank.is_some())
            .collect();
        ranked.sort_by(|a, b| crate::popular_order(a, b));
        for entry in ranked.into_iter().take(12) {
            let mut item = ShelfItem::new(crate::to_media(entry.manga.clone(), entry.kind));
            if let Some(rank) = entry.popularity_rank.and_then(|r| i32::try_from(r).ok()) {
                item = item.rank(rank);
            }
            items.push(item);
        }
    } else {
        let limit = if key == "latest_novels" {
            NOVEL_CARDS
        } else {
            50
        };
        for item in block(data, field).iter().take(limit) {
            let Ok(entry) = resolved(item, catalog) else {
                continue;
            };
            let id = identity(&entry);
            if !seen.insert(id.clone()) {
                continue;
            }
            let mut shelf_item = ShelfItem::new(entry.into_media());
            if style == ShelfStyle::Updates {
                for update in recent_updates(item, id.0, details.get(&id), show_locked) {
                    shelf_item = shelf_item.update(update);
                }
                if shelf_item.updates.is_empty() {
                    continue;
                }
            }
            items.push(shelf_item);
        }
    }
    if items.is_empty() {
        return Ok(None);
    }
    let mut shelf = Shelf::new(style, items);
    if let Some(id) = target {
        shelf = shelf.listing(listing_target(id, title));
    }
    Ok(Some(component(title, HomeComponentValue::Shelf(shelf))))
}

fn has_genre(entry: &CatalogEntry, genre: &str) -> bool {
    entry
        .manga
        .tags
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|g| g.eq_ignore_ascii_case(genre))
}
fn genre_tiles(catalog: &[CatalogEntry]) -> Option<HomeComponent> {
    let mut counts = HashMap::new();
    for entry in catalog {
        for genre in entry.manga.tags.as_deref().unwrap_or_default() {
            *counts.entry(genre.as_str()).or_insert(0usize) += 1;
        }
    }
    let mut genres: Vec<_> = counts.into_iter().collect();
    genres.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let mut tiles = vec![Tile::new(
        "Browse all",
        LinkValue::Listing(listing_target("browse", "Browse all")),
    )];
    tiles.extend(
        genres
            .into_iter()
            .filter(|(g, _)| g.len() <= 64)
            .take(20)
            .map(|(g, _)| {
                Tile::new(
                    g,
                    LinkValue::Listing(listing_target(&format!("genre:{g}"), g)),
                )
            }),
    );
    Some(component("Browse", HomeComponentValue::Tiles(tiles)))
}

fn section_order(data: &Value) -> Vec<&str> {
    if let Some(config) = data.get("blocksConfig").and_then(Value::as_array) {
        let mut config: Vec<_> = config
            .iter()
            .filter(|c| c.get("enabled").and_then(Value::as_bool) == Some(true))
            .collect();
        config.sort_by_key(|c| c.get("order").and_then(Value::as_i64).unwrap_or(i64::MAX));
        config
            .into_iter()
            .filter_map(|c| c.get("key").and_then(Value::as_str))
            .collect()
    } else {
        vec![
            "novels",
            "popular",
            "staff_picks",
            "latest_series",
            "latest_novels",
        ]
    }
}

fn build_home(
    data: &Value,
    catalog: &[CatalogEntry],
    details: &Details,
    show_locked: bool,
) -> Result<HomeLayout> {
    let mut components = Vec::new();
    components.extend(featured(data, catalog));
    // The novel posters and latest novel cards repeat the same titles on this site. Prefer the
    // latter's richer release feed when it contains the poster row's titles.
    let order = section_order(data);
    let mut recent = if order.contains(&"latest_novels") {
        shelf(data, "latest_novels", catalog, details, show_locked)?
    } else {
        None
    };
    let novel_updates: HashSet<_> = match recent.as_ref().map(|c| &c.value) {
        Some(HomeComponentValue::Shelf(shelf)) => shelf
            .items
            .iter()
            .map(|item| (item.entry.kind(), item.entry.key().to_owned()))
            .collect(),
        _ => HashSet::new(),
    };
    let novels = block(data, "novels");
    let duplicate_novels = !novels.is_empty()
        && novels.iter().all(|v| {
            crate::parse_entry(v)
                .ok()
                .is_some_and(|e| novel_updates.contains(&identity(&e)))
        });
    let mut seen = HashSet::new();
    for key in order {
        if !seen.insert(key) || (key == "novels" && duplicate_novels) {
            continue;
        }
        if key == "latest_novels" {
            components.extend(recent.take());
        } else {
            components.extend(shelf(data, key, catalog, details, show_locked)?);
        }
    }
    components.extend(genre_tiles(catalog));
    Ok(HomeLayout { components })
}

fn ordered_catalog(id: &str, mut entries: Vec<CatalogEntry>) -> Result<Vec<CatalogEntry>> {
    match id {
        "browse" => crate::sort_browse(&mut entries),
        "popular" => entries.sort_by(crate::popular_order),
        "novels" => {
            entries.retain(|e| e.kind == MediaKind::Novel);
            entries.sort_by(crate::popular_order);
        }
        _ => {
            let genre = id
                .strip_prefix("genre:")
                .filter(|g| !g.is_empty())
                .ok_or(Error::Unsupported)?;
            entries.retain(|e| has_genre(e, genre));
            crate::sort_browse(&mut entries);
        }
    }
    Ok(entries)
}

fn latest_entries(data: &Value, catalog: &[CatalogEntry], novels: bool) -> Result<Vec<MediaEntry>> {
    let values = data
        .get("allSeries")
        .and_then(Value::as_array)
        .ok_or_else(crate::malformed)?;
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for item in values {
        let Ok(entry) = resolved(item, catalog) else {
            continue;
        };
        if (entry.kind == MediaKind::Novel) != novels
            || !item
                .get("chapters")
                .and_then(Value::as_array)
                .is_some_and(|c| !c.is_empty())
            || !seen.insert(identity(&entry))
        {
            continue;
        }
        entries.push(entry.into_media());
    }
    Ok(entries)
}

pub fn listing(id: &str, page: i32) -> Result<MediaPageResult> {
    let entries = if matches!(id, "latest" | "latest-novels") {
        // Catalog entries carry the tags and content ratings the latest feed omits.
        let mut pages = crate::fetch_all(&["/latest".into(), "/browse".into()]).into_iter();
        let latest = pages.next().ok_or_else(crate::malformed)??;
        let browse = pages.next().ok_or_else(crate::malformed)??;
        let catalog = crate::parse_catalog(&crate::next_data(&browse.body)?)?;
        latest_entries(
            &crate::next_data(&latest.body)?,
            &catalog,
            id == "latest-novels",
        )?
    } else {
        ordered_catalog(id, crate::catalog()?)?
            .into_iter()
            .map(CatalogEntry::into_media)
            .collect()
    };
    crate::paged(entries, page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::catalog::validate_home;
    use ito_rs::models::featured::HomeFeatures;
    use serde_json::json;

    fn comic(id: i64, title: &str, rank: i64) -> Value {
        json!({"series_id":id,"title":title,"type":"Manhwa","status":"Ongoing","year":2020,
            "categories":["Action","Fantasy"],"popularityRank":rank,"cover":"thumbnail.png",
            "description":"<p>A story &amp; an adventure.</p>"})
    }
    fn novel() -> Value {
        json!({"novel_id":12,"title":"I'm a Young God, Won't you Raise Me?","type":"Web Novel",
            "status":"Ongoing","cover":"thumbnail.webp","categories":["Action"]})
    }
    fn chapters() -> Vec<Value> {
        vec![
            json!({"token":"0000000000000003","chapter":"86.00","release_date":1789657200,"price":"50.00"}),
            json!({"token":"0000000000000002","chapter":"85.00","release_date":1789398000,"price":"50.00"}),
            json!({"token":"0000000000000001","chapter":"66.00","release_date":1785166238,"price":"50.00"}),
        ]
    }
    #[test]
    fn complete_home_validates_ranking_banner_summary_order_and_legacy_lowering() {
        let first = comic(2, "Omniscient Reader's Viewpoint", 1);
        let second = comic(1, "Solo Leveling", 9);
        let catalog = vec![
            crate::parse_entry(&second).expect("entry"),
            crate::parse_entry(&first).expect("entry"),
        ];
        let data = json!({
            "carousel":[{"series_id":2,"title":"Omniscient Reader's Viewpoint","image":"carousel-1762513823920.webp","categories":["Action"]}],
            "staffPicks":{"blocks":[{"series":[second]}]},
            "latestEntries":{"blocks":[{"series":[{"series_id":2,"title":"Omniscient Reader's Viewpoint","type":"Manhwa","chapters":[
                {"token":"31f5932aae4d1ce6","chapter":"315.00","title":"Giant Fable (Part 4)","release_date":1795996614}]}]}]},
            "blocksConfig":[{"key":"staff_picks","enabled":true,"order":3},{"key":"popular","enabled":true,"order":2},{"key":"latest_series","enabled":true,"order":4}]
        });
        let layout = build_home(&data, &catalog, &HashMap::new(), true).expect("home");
        validate_home(&layout).expect("rich home validates");
        assert_eq!(
            layout
                .components
                .iter()
                .filter_map(|c| c.title.as_deref())
                .collect::<Vec<_>>(),
            ["Featured", "Popular", "Staff Picks", "Latest", "Browse"]
        );
        let HomeComponentValue::Featured(featured) = &layout.components[0].value else {
            panic!("hero");
        };
        assert_eq!(featured.auto_advance, Some(5.0));
        assert_eq!(
            featured.items[0].summary.as_deref(),
            Some("A story & an adventure.")
        );
        assert!(
            featured.items[0]
                .banner
                .as_deref()
                .expect("banner")
                .contains("/carousel/")
        );
        let HomeComponentValue::Shelf(shelf) = &layout.components[1].value else {
            panic!("ranked");
        };
        assert_eq!(
            shelf.items.iter().map(|i| i.rank).collect::<Vec<_>>(),
            [Some(1), Some(9)]
        );
        assert_eq!(shelf.items[0].entry.key(), "2");
        validate_home(&layout.downgraded(HomeFeatures::NONE)).expect("legacy home validates");
    }
    #[test]
    fn recent_updates_merge_tokens_sort_dates_cap_and_hide_early_access() {
        let mut item = novel();
        let mut units = chapters();
        units.reverse();
        units.push(units[0].clone());
        item["chapters"] = json!(units);
        let detail = (
            json!({"novels":{"unlock_policy":"ROLLING_LATEST","locked_chapter_count":2},"chapters":chapters()}),
            Some(1796057117.0),
        );
        let updates = recent_updates(&item, MediaKind::Novel, Some(&detail), true);
        assert_eq!(
            updates.iter().map(|u| u.number).collect::<Vec<_>>(),
            [Some(86.0), Some(85.0), Some(66.0)]
        );
        assert_eq!(
            updates.iter().map(|u| u.locked).collect::<Vec<_>>(),
            [true, true, false]
        );
        let hidden = recent_updates(&item, MediaKind::Novel, Some(&detail), false);
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].number, Some(66.0));
        let many = json!({"chapters":(0..8).map(|n| json!({"token":format!("{n:016}"),"chapter":n,"release_date":100+n})).collect::<Vec<_>>()});
        let capped = recent_updates(&many, MediaKind::Manga, None, true);
        assert_eq!(capped.len(), 4);
        assert_eq!(capped[0].number, Some(7.0));
    }
    #[test]
    fn repeated_novel_posters_are_removed_but_update_row_stays() {
        let mut n = novel();
        n["chapters"] = json!(chapters());
        let data = json!({"novels":{"blocks":[{"series":[n.clone()]}]},"latestNovels":{"blocks":[{"series":[n.clone()]}]}});
        let details: Details = HashMap::from([(
            (MediaKind::Novel, "12".to_owned()),
            (
                json!({"novels":{"unlock_policy":"ROLLING_LATEST","locked_chapter_count":2},"chapters":chapters()}),
                Some(1796057117.0),
            ),
        )]);
        let layout = build_home(
            &data,
            &[crate::parse_entry(&n).expect("novel")],
            &details,
            true,
        )
        .expect("home");
        assert!(
            !layout
                .components
                .iter()
                .any(|c| c.title.as_deref() == Some("Novels"))
        );
        assert!(
            layout
                .components
                .iter()
                .any(|c| c.title.as_deref() == Some("Latest Novels"))
        );
        validate_home(&layout).expect("valid");
    }
    #[test]
    fn novel_updates_without_verified_detail_are_never_shown_in_either_mode() {
        let mut n = novel();
        n["chapters"] = json!(chapters());
        let data = json!({"novels":{"blocks":[{"series":[n.clone()]}]},"latestNovels":{"blocks":[{"series":[n.clone()]}]}});
        let catalog = [crate::parse_entry(&n).expect("novel")];
        for show_locked in [true, false] {
            let layout = build_home(&data, &catalog, &HashMap::new(), show_locked).expect("home");
            assert!(
                !layout
                    .components
                    .iter()
                    .any(|c| c.title.as_deref() == Some("Latest Novels"))
            );
        }
        assert!(recent_updates(&n, MediaKind::Novel, None, true).is_empty());
        // A detail DTO that does not list the chapter is not a match either.
        let other = (
            json!({"novels":{},"chapters":[{"token":"ffffffffffffffff","chapter":"1.00"}]}),
            Some(1796057117.0),
        );
        assert!(recent_updates(&n, MediaKind::Novel, Some(&other), true).is_empty());
    }
    #[test]
    fn unknown_lock_state_is_dropped_not_shown_free() {
        let mut n = novel();
        n["chapters"] = json!([{"token":"0000000000000003","chapter":"86.00","release_date":1789657200},
            {"token":"0000000000000001","chapter":"66.00","release_date":1785166238}]);
        // A scheduled public release needs the server clock, which this detail lacks.
        let detail = (
            json!({"novels":{"unlock_policy":"ROLLING_LATEST"},"chapters":[
                {"token":"0000000000000003","chapter":"86.00","price":"50.00","public_release":1796999999},
                {"token":"0000000000000001","chapter":"66.00","price":"0"}]}),
            None,
        );
        for show_locked in [false, true] {
            let updates = recent_updates(&n, MediaKind::Novel, Some(&detail), show_locked);
            assert_eq!(updates.len(), 1);
            assert_eq!(updates[0].number, Some(66.0));
            assert!(!updates[0].locked);
        }
    }
    #[test]
    fn listings_use_site_rank_genres_kinds_and_real_pagination() {
        let mut entries = vec![
            crate::parse_entry(&comic(1, "Zeta", 9)).expect("entry"),
            crate::parse_entry(&comic(2, "Alpha", 1)).expect("entry"),
            crate::parse_entry(&novel()).expect("entry"),
        ];
        entries[0].likes = 1000;
        let ranked = ordered_catalog("popular", entries.clone()).expect("listing");
        assert_eq!(ranked[0].manga.key, "2");
        let genre = ordered_catalog("genre:fantasy", entries.clone()).expect("genre");
        assert_eq!(genre.len(), 2);
        assert_eq!(genre[0].manga.title, "Alpha");
        assert_eq!(
            ordered_catalog("novels", entries.clone())
                .expect("novels")
                .len(),
            1
        );
        assert!(ordered_catalog("no-such-listing", entries).is_err());
        let data = json!({"allSeries":[{"title":"malformed, no identifier","chapters":chapters()},{"series_id":2,"title":"Alpha","type":"Manhwa","chapters":chapters()}, {"novel_id":12,"title":"Novel","type":"Web Novel","chapters":chapters()}]});
        let catalog = [crate::parse_entry(&comic(2, "Alpha", 1)).expect("entry")];
        let comics = latest_entries(&data, &catalog, false).expect("comics");
        assert_eq!(comics.len(), 1);
        assert_eq!(comics[0].kind(), MediaKind::Manga);
        assert_eq!(
            latest_entries(&data, &catalog, true).expect("novels")[0].kind(),
            MediaKind::Novel
        );
    }
    #[test]
    fn genre_tiles_only_link_to_observed_genres_and_all_targets_are_served() {
        let entries = vec![crate::parse_entry(&comic(2, "ORV", 1)).expect("entry")];
        let tiles = genre_tiles(&entries).expect("tiles");
        let HomeComponentValue::Tiles(tiles) = tiles.value else {
            panic!("tiles");
        };
        for tile in tiles {
            let LinkValue::Listing(target) = tile.value else {
                panic!("listing");
            };
            assert!(
                !ordered_catalog(&target.id, entries.clone())
                    .expect("served target")
                    .is_empty()
            );
        }
    }
    #[test]
    fn catalog_backed_hero_preserves_observed_summary_and_utf8_excerpt() {
        let catalog = vec![crate::parse_entry(&comic(2, "ORV", 1)).expect("entry")];
        let data =
            json!({"carousel":[{"series_id":2,"title":"ORV"},{"series_id":2,"title":"duplicate"}]});
        let component = featured(&data, &catalog).expect("catalog-backed hero");
        let HomeComponentValue::Featured(hero) = component.value else {
            panic!("hero");
        };
        assert_eq!(hero.items.len(), 1);
        assert_eq!(hero.items[0].entry.key(), "2");
        assert!(hero.items[0].banner.is_none());
        assert_eq!(
            hero.items[0].summary.as_deref(),
            Some("A story & an adventure.")
        );
        let text = excerpt(&"한글".repeat(1000));
        assert!(text.len() <= 2048);
        assert!(text.ends_with('…'));
        assert_eq!(
            build_id(&json!({"buildId":"SJUAxRSeSixZEj5unG9ue"})),
            Some("SJUAxRSeSixZEj5unG9ue")
        );
        assert_eq!(build_id(&json!({"buildId":"../escape"})), None);
    }
    #[test]
    fn enrichment_plan_only_contains_unique_latest_novels_not_hero_details() {
        let data = json!({
            "carousel":[
                {"series_id":2,"title":"Omniscient Reader's Viewpoint"},
                {"novel_id":8,"title":"Novel carousel entry"}],
            "latestNovels":{"blocks":[{"series":[
                novel(), novel(), comic(2,"Unexpected comic",1),
                {"novel_id":8,"title":"Omniscient Reader's Viewpoint","type":"Web Novel"}
            ]}]}
        });
        assert_eq!(
            novel_detail_ids(&data),
            [
                (MediaKind::Novel, "12".into()),
                (MediaKind::Novel, "8".into()),
            ]
        );
        assert!(novel_detail_ids(&json!({"carousel":[{"series_id":2}]})).is_empty());
    }
}
