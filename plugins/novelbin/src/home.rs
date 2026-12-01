//! The home page: the popular ranking, the latest updates with their newest chapters, completed
//! novels and tiles for the status and genre lists.

use crate::{
    array, catalog_key, get_json_all, has_catalog_slug, host_error, novel_from_row,
    require_usable_rows, safe_segment, split_chapter_title, string, with_legacy_list,
};
use ito_rs::catalog::{MAX_SHELF_ITEMS, MAX_SHELF_TEXT_BYTES, MAX_SHELF_UPDATES, MAX_TILES};
use ito_rs::models::featured::{Featured, FeaturedChip, FeaturedItem, HomeFeatures};
use ito_rs::models::novel::Novel;
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
};
use ito_rs::{Error, Result};
use serde_json::Value;
use std::collections::HashSet;

const POPULAR: &str = "lists/web_popular.json";
const LATEST: &str = "lists/web_latest_1.json";
const COMPLETED: &str = "lists/web_status_completed_1.json";
/// Unlike the list files, the genre index is served without the `web_` prefix.
const GENRES: &str = "lists/home_genres.json";
/// Four popular spotlights and four latest chapter lists fit in two enrichment chunks.
const SPOTLIGHTS: usize = 4;
const ENRICHED_NOVELS: usize = 4;
/// The popularity ranking shows its top ten titles, whether or not the host shows spotlights.
const POPULAR_RANKS: usize = 10;
/// The two status lists the site links to from its home page.
const STATUS_TILES: [(&str, &str); 2] = [("ongoing", "Ongoing"), ("completed", "Completed")];

/// One row of a catalog list: the novel, and the numeric id the chapter files are named after.
pub struct Row {
    id: Option<u64>,
    novel: Novel,
}

/// The usable rows of a catalog list, in the site's order and without repeats.
fn rows(data: &Value) -> Result<Vec<Row>> {
    let items = array(data).ok_or_else(host_error)?;
    require_usable_rows(items)?;
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|item| has_catalog_slug(item))
        .map(|item| {
            Ok(Row {
                id: item.get("id").and_then(Value::as_u64),
                novel: novel_from_row(item)?,
            })
        })
        .filter(|row| {
            row.as_ref()
                .is_ok_and(|row| seen.insert(row.novel.key.clone()))
        })
        .collect()
}

pub fn listing(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}

pub fn home(features: HomeFeatures) -> Result<HomeLayout> {
    let paths = [POPULAR, LATEST, COMPLETED, GENRES].map(String::from);
    let mut loaded = get_json_all(&paths).into_iter();
    let mut next = |path: &str| {
        let result = loaded.next().unwrap_or_else(|| Err(host_error()));
        // Only the list files have a legacy fallback.
        with_legacy_list(path, result)
    };
    let mut popular = next(POPULAR).and_then(|data| rows(&data));
    let latest = next(LATEST).and_then(|data| rows(&data));
    let completed = next(COMPLETED).and_then(|data| rows(&data));
    let genres = next(GENRES);

    let updates = enrich(
        popular.as_mut().ok(),
        latest.as_ref().ok().map(Vec::as_slice),
        features,
    );
    let mut components = Vec::new();
    let mut first_error: Option<Error> = None;
    match popular {
        Ok(rows) => components.extend(popular_components(
            rows,
            features.contains(HomeFeatures::FEATURED),
        )),
        Err(error) => {
            first_error = Some(error);
        }
    }
    for section in [
        latest.map(|rows| latest_shelf(rows, updates)),
        completed.map(completed_shelf),
    ] {
        match section {
            Ok(Some(component)) => components.push(component),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if let Ok(data) = &genres
        && let Some(component) = browse_tiles(data)
    {
        components.push(component);
    }
    if components.is_empty()
        && let Some(error) = first_error
    {
        return Err(error);
    }
    Ok(HomeLayout { components })
}

/// The files one enrichment batch reads: a detail file per spotlight, then a chapter file per
/// latest novel that has a numeric id. `chapter_slots` maps each latest novel to its index in
/// `paths`, or to `None` when it has no chapter file.
struct Enrichment {
    paths: Vec<String>,
    chapter_slots: Vec<Option<usize>>,
}

fn plan_enrichment(spotlight_keys: &[String], latest_ids: &[Option<u64>]) -> Enrichment {
    let mut paths: Vec<String> = spotlight_keys
        .iter()
        .map(|key| format!("novel/{key}.json"))
        .collect();
    let chapter_slots = latest_ids
        .iter()
        .map(|&id| {
            id.map(|id| {
                paths.push(format!("chapters/{id}.json"));
                paths.len() - 1
            })
        })
        .collect();
    Enrichment {
        paths,
        chapter_slots,
    }
}

/// The newest chapter updates of each latest novel, read from the responses that
/// `plan_enrichment` requested. A novel without a chapter file, or whose file failed or is not a
/// list, has no updates.
fn chapter_updates(
    chapter_slots: &[Option<usize>],
    responses: &mut [Option<Result<Value>>],
) -> Vec<Vec<ShelfUpdate>> {
    chapter_slots
        .iter()
        .map(|&slot| {
            slot.and_then(|index| responses.get_mut(index)?.take())
                .and_then(Result::ok)
                .and_then(|data| data.as_array().map(|rows| recent_updates(rows)))
                .unwrap_or_default()
        })
        .collect()
}

/// Detail and chapter requests share one bounded batch; only ask for decorations the host shows.
fn enrich(
    mut popular: Option<&mut Vec<Row>>,
    latest: Option<&[Row]>,
    features: HomeFeatures,
) -> Vec<Vec<ShelfUpdate>> {
    let spotlight_count = if features.contains(HomeFeatures::FEATURED) {
        popular
            .as_ref()
            .map_or(0, |rows| rows.len().min(SPOTLIGHTS))
    } else {
        0
    };
    let spotlight_keys: Vec<String> = popular
        .as_ref()
        .into_iter()
        .flat_map(|rows| rows.iter().take(spotlight_count))
        .map(|row| row.novel.key.clone())
        .collect();
    let latest_rows = if features.contains(HomeFeatures::SHELVES) {
        latest.unwrap_or_default()
    } else {
        &[]
    };
    let latest_ids: Vec<Option<u64>> = latest_rows
        .iter()
        .take(ENRICHED_NOVELS)
        .map(|row| row.id)
        .collect();
    let plan = plan_enrichment(&spotlight_keys, &latest_ids);
    let mut responses: Vec<Option<Result<Value>>> =
        get_json_all(&plan.paths).into_iter().map(Some).collect();
    if let Some(rows) = popular.as_mut() {
        for (index, row) in rows.iter_mut().take(spotlight_count).enumerate() {
            if let Some(Ok(details)) = responses.get_mut(index).and_then(Option::take) {
                enrich_spotlight(row, &details);
            }
        }
    }
    chapter_updates(&plan.chapter_slots, &mut responses)
}

/// Failed or mismatched detail responses leave the catalog card untouched.
fn enrich_spotlight(row: &mut Row, details: &Value) {
    if let Ok(mut novel) = novel_from_row(details)
        && novel.key == row.novel.key
    {
        novel.cover = novel.cover.or_else(|| row.novel.cover.take());
        row.novel = novel;
    }
}

/// The newest chapters of a chapter file, newest first. The file lists chapters oldest to newest
/// and carries no dates, so an update has a number and a title only.
fn recent_updates(chapters: &[Value]) -> Vec<ShelfUpdate> {
    chapters
        .iter()
        .rev()
        .filter_map(|chapter| string(chapter, "title"))
        .filter(|title| !title.trim().is_empty())
        .map(|title| {
            let mut update = ShelfUpdate::new();
            match split_chapter_title(&title) {
                Some((number, name)) => {
                    update = update.number(number);
                    if !name.is_empty() {
                        update = update.title(name);
                    }
                }
                None => update = update.title(title.trim()),
            }
            update
        })
        .take(MAX_SHELF_UPDATES)
        .collect()
}

fn component(title: &str, shelf: Shelf) -> HomeComponent {
    HomeComponent {
        title: Some(title.into()),
        subtitle: None,
        value: HomeComponentValue::Shelf(shelf),
    }
}

fn items(rows: Vec<Row>) -> impl Iterator<Item = ShelfItem> {
    rows.into_iter()
        .take(MAX_SHELF_ITEMS)
        .map(|row| ShelfItem::new(MediaEntry::Novel(row.novel)))
}

/// The site's popularity ranking, in rank order; the first title has rank `first_rank`.
fn popular_shelf(rows: Vec<Row>, first_rank: i32) -> Option<HomeComponent> {
    let items: Vec<ShelfItem> = items(rows)
        .enumerate()
        .map(|(offset, item)| item.rank(first_rank + offset as i32))
        .collect();
    (!items.is_empty()).then(|| {
        component(
            "Popular novels",
            Shelf::new(ShelfStyle::Ranked, items).listing(listing("popular", "Popular novels")),
        )
    })
}

/// With a host that shows featured components, the first four of the site's top ten are
/// spotlights and the rest keep their ranks 5 to 10. Other hosts get the top ten as one ranked
/// list, numbered from 1.
fn popular_components(mut rows: Vec<Row>, featured_supported: bool) -> Vec<HomeComponent> {
    rows.truncate(POPULAR_RANKS);
    if !featured_supported {
        return popular_shelf(rows, 1).into_iter().collect();
    }
    let split = rows.len().min(SPOTLIGHTS);
    let remaining = rows.split_off(split);
    let featured: Vec<FeaturedItem> = rows.into_iter().map(|row| spotlight(row.novel)).collect();
    let mut components = Vec::new();
    if !featured.is_empty() {
        components.push(HomeComponent {
            title: Some("Popular novels".into()),
            subtitle: None,
            value: HomeComponentValue::Featured(
                Featured::new(featured).listing(listing("popular", "Popular novels")),
            ),
        });
    }
    if let Some(component) = popular_shelf(remaining, split as i32 + 1) {
        components.push(component);
    }
    components
}

/// A spotlight card with up to four genre chips. The summary is left unset: the card's entry
/// carries the novel's own description.
fn spotlight(novel: Novel) -> FeaturedItem {
    let mut item = FeaturedItem::new(MediaEntry::Novel(novel));
    if let MediaEntry::Novel(novel) = &item.entry {
        let genres = novel
            .tags
            .as_deref()
            .unwrap_or_default()
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>();
        for genre in genres {
            item = item.chip(FeaturedChip::genre(genre));
        }
    }
    item
}

/// Keep the latest feed in site order, including novels whose chapter file could not be loaded.
/// Hosts without shelf support do not fetch chapter files.
fn latest_shelf(rows: Vec<Row>, updates: Vec<Vec<ShelfUpdate>>) -> Option<HomeComponent> {
    let see_all = listing("latest", "Latest updates");
    let style = if updates.iter().any(|updates| !updates.is_empty()) {
        ShelfStyle::Updates
    } else {
        ShelfStyle::Posters
    };
    let mut updates = updates.into_iter();
    let items: Vec<ShelfItem> = items(rows)
        .map(|item| {
            updates
                .next()
                .unwrap_or_default()
                .into_iter()
                .fold(item, ShelfItem::update)
        })
        .collect();
    (!items.is_empty())
        .then(|| component("Latest updates", Shelf::new(style, items).listing(see_all)))
}

fn completed_shelf(rows: Vec<Row>) -> Option<HomeComponent> {
    let items: Vec<ShelfItem> = items(rows).collect();
    (!items.is_empty()).then(|| {
        component(
            "Completed novels",
            Shelf::new(ShelfStyle::Posters, items)
                .listing(listing("status:completed", "Completed novels")),
        )
    })
}

/// Tiles for the status lists and the genres of the site's genre index. A tile group holds at most
/// `MAX_TILES`, so when the site has more genres than fit, the ones with the fewest novels are left
/// out and the rest keep the site's order.
fn browse_tiles(genres: &Value) -> Option<HomeComponent> {
    let mut tiles: Vec<Tile> = STATUS_TILES
        .iter()
        .map(|(slug, name)| {
            Tile::new(
                format!("{name} novels"),
                LinkValue::Listing(listing(
                    &format!("status:{slug}"),
                    &format!("{name} novels"),
                )),
            )
        })
        .collect();
    tiles.push(Tile::new(
        "Hot novels",
        LinkValue::Listing(listing("genre:hot", "Hot novels")),
    ));
    let mut genres: Vec<(usize, u64, String, String)> = genres
        .as_array()?
        .iter()
        .filter_map(|genre| {
            let slug = string(genre, "slug")?;
            let name = string(genre, "name").filter(|name| !name.trim().is_empty())?;
            let key = catalog_key(&slug).filter(|key| safe_segment(key).is_some())?;
            let name = name.trim();
            if name.len() > MAX_SHELF_TEXT_BYTES {
                return None;
            }
            let count = genre.get("count").and_then(Value::as_u64).unwrap_or(0);
            Some((0, count, key.into_owned(), name.to_owned()))
        })
        .collect();
    for (position, genre) in genres.iter_mut().enumerate() {
        genre.0 = position;
    }
    let room = MAX_TILES - tiles.len();
    if genres.len() > room {
        genres.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        genres.truncate(room);
        genres.sort_by_key(|genre| genre.0);
    }
    tiles.extend(genres.into_iter().map(|(_, _, slug, name)| {
        Tile::new(
            name.clone(),
            LinkValue::Listing(listing(&format!("genre:{slug}"), &name)),
        )
    }));
    Some(HomeComponent {
        title: Some("Browse".into()),
        subtitle: None,
        value: HomeComponentValue::Tiles(tiles),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::catalog::validate_home;
    use serde_json::json;

    fn row_data(count: usize) -> Value {
        Value::Array(
            (0..count)
                .map(|index| {
                    json!({
                        "id": 1000 + index,
                        "title": format!("Story {index}"),
                        "slug": format!("story-{index}"),
                        "cover": format!("https://boxnovela.b-cdn.net/thumbnail/story-{index}.jpg"),
                    })
                })
                .collect(),
        )
    }

    fn chapter_rows(titles: &[&str]) -> Vec<Value> {
        titles
            .iter()
            .enumerate()
            .map(|(index, title)| json!({"id": index, "tocIndex": index, "title": title}))
            .collect()
    }

    fn shelf(component: &HomeComponent) -> &Shelf {
        let HomeComponentValue::Shelf(shelf) = &component.value else {
            panic!("expected a shelf");
        };
        shelf
    }

    #[test]
    fn popular_spotlights_do_not_repeat_and_remaining_ranks_keep_their_positions() {
        let components = popular_components(rows(&row_data(10)).expect("rows"), true);
        let HomeComponentValue::Featured(featured) = &components[0].value else {
            panic!("expected featured");
        };
        assert_eq!(
            featured
                .items
                .iter()
                .map(|item| item.entry.key())
                .collect::<Vec<_>>(),
            ["story-0", "story-1", "story-2", "story-3"]
        );
        assert!(featured.auto_advance.is_none());
        assert!(featured.items.iter().all(|item| item.banner.is_none()
            && item.badge.is_none()
            && item.summary.is_none()
            && item.chips.is_empty()));
        assert_eq!(featured.listing.as_ref().expect("see all").id, "popular");
        let ranked = shelf(&components[1]);
        assert_eq!(
            ranked
                .items
                .iter()
                .map(|item| item.rank)
                .collect::<Vec<_>>(),
            (5..=10).map(Some).collect::<Vec<_>>()
        );
        assert_eq!(ranked.items[0].entry.key(), "story-4");
        assert_eq!(ranked.listing.as_ref().expect("see all").id, "popular");
        assert_eq!(
            popular_components(rows(&row_data(2)).expect("rows"), true).len(),
            1
        );
    }

    #[test]
    fn hosts_without_featured_get_the_top_ten_ranked_from_one() {
        let components = popular_components(rows(&row_data(12)).expect("rows"), false);
        assert_eq!(components.len(), 1);
        let ranked = shelf(&components[0]);
        assert_eq!(
            ranked
                .items
                .iter()
                .map(|item| item.rank)
                .collect::<Vec<_>>(),
            (1..=10).map(Some).collect::<Vec<_>>()
        );
    }

    #[test]
    fn genre_names_the_sdk_would_reject_are_skipped() {
        let long = "x".repeat(MAX_SHELF_TEXT_BYTES + 1);
        let component = browse_tiles(&json!([
            {"name": long, "slug": "long", "count": 1},
            {"name": "   ", "slug": "blank", "count": 1},
            {"name": "Action", "slug": "action", "count": 1},
        ]))
        .expect("tiles");
        let HomeComponentValue::Tiles(tiles) = &component.value else {
            panic!("expected tiles");
        };
        let titles: Vec<_> = tiles.iter().map(|tile| tile.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Ongoing novels", "Completed novels", "Hot novels", "Action"]
        );
        validate_home(&HomeLayout {
            components: vec![component],
        })
        .expect("tiles validate");
    }

    #[test]
    fn spotlight_details_supply_real_chips_and_preserve_the_card_on_failure() {
        // Trimmed fields from the observed Memories detail file.
        let card = json!([{
            "id": 9100500, "title": "Memories", "slug": "memories",
            "cover": "https://boxnovela.b-cdn.net/thumbnail/memories.jpg"
        }]);
        let mut row = rows(&card).expect("card").remove(0);
        enrich_spotlight(&mut row, &json!({"unexpected": []}));
        enrich_spotlight(&mut row, &json!({"slug": "other", "title": "Other"}));
        assert_eq!(row.novel.title, "Memories");
        assert!(row.novel.description.is_none());
        enrich_spotlight(
            &mut row,
            &json!({
                "id": 9100500, "slug": "memories", "title": "Memories", "author": "Dim Leon",
                "description": "Toast to the ones here today,",
                "genres": ["Dark", "Sexy", "Romance"], "status": "Ongoing", "total_chapters": 38
            }),
        );
        let item = spotlight(row.novel);
        assert!(item.summary.is_none());
        assert_eq!(
            item.chips
                .iter()
                .filter_map(|chip| chip.text.as_deref())
                .collect::<Vec<_>>(),
            ["Dark", "Sexy", "Romance"]
        );
        let MediaEntry::Novel(novel) = &item.entry else {
            panic!("expected novel");
        };
        assert_eq!(
            novel.authors.as_deref(),
            Some(["Dim Leon".to_owned()].as_slice())
        );
        assert_eq!(
            novel.cover.as_deref(),
            Some("https://boxnovela.b-cdn.net/thumbnail/memories.jpg")
        );
        validate_home(&HomeLayout {
            components: vec![HomeComponent {
                title: None,
                subtitle: None,
                value: HomeComponentValue::Featured(Featured::new(vec![item])),
            }],
        })
        .expect("rich details validate");
    }

    #[test]
    fn rows_keep_the_site_order_and_drop_repeats_and_unusable_slugs() {
        let data = json!([
            {"id": 1, "title": "One", "slug": "one"},
            {"id": 2, "title": "No slug"},
            {"id": 3, "title": "Bad", "slug": "bad/slug"},
            {"id": 1, "title": "One again", "slug": "one"},
            {"id": 4, "title": "Four", "slug": "four"},
        ]);
        let keys: Vec<_> = rows(&data)
            .expect("rows with usable slugs")
            .into_iter()
            .map(|row| (row.id, row.novel.key))
            .collect();
        assert_eq!(
            keys,
            [(Some(1), "one".to_owned()), (Some(4), "four".to_owned())]
        );
        assert!(rows(&json!([{"title": "No slug"}])).is_err());
    }

    #[test]
    fn recent_updates_are_the_newest_four_with_numbers_and_clean_titles() {
        // Tail of the live Seed of Possession chapter file, with an earlier row to test the cap.
        let chapters = chapter_rows(&[
            "Chapter 1: Mysterious man",
            "Chapter 65: Trial ( Part 2 )",
            "Chapter 66: Unleashing the Secret",
            "Chapter 67: The Connections",
            "Epilogue",
        ]);
        let updates = recent_updates(&chapters);
        assert_eq!(updates.len(), MAX_SHELF_UPDATES);
        assert_eq!(
            updates
                .iter()
                .map(|update| update.number)
                .collect::<Vec<_>>(),
            [None, Some(67.0), Some(66.0), Some(65.0)]
        );
        assert_eq!(
            updates
                .iter()
                .map(|update| update.title.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("Epilogue"),
                Some("The Connections"),
                Some("Unleashing the Secret"),
                Some("Trial ( Part 2 )")
            ]
        );
        assert!(
            updates
                .iter()
                .all(|update| !update.locked && update.date.is_none())
        );
    }

    #[test]
    fn a_bare_chapter_number_has_no_title() {
        let updates = recent_updates(&chapter_rows(&["Chapter 12"]));
        assert_eq!(updates[0].number, Some(12.0));
        assert_eq!(updates[0].title, None);
    }

    #[test]
    fn blank_titles_do_not_use_up_the_update_slots() {
        let chapters = chapter_rows(&["Chapter 1: A", "Chapter 2: B", "   ", "Chapter 4: D"]);
        let updates = recent_updates(&chapters);
        assert_eq!(
            updates
                .iter()
                .map(|update| update.number)
                .collect::<Vec<_>>(),
            [Some(4.0), Some(2.0), Some(1.0)]
        );
    }

    #[test]
    fn enrichment_requests_stay_aligned_with_latest_rows_that_lack_ids() {
        let plan = plan_enrichment(&["a".to_owned()], &[None, Some(5), None, Some(7)]);
        assert_eq!(
            plan.paths,
            ["novel/a.json", "chapters/5.json", "chapters/7.json"]
        );
        assert_eq!(plan.chapter_slots, [None, Some(1), None, Some(2)]);
        let mut responses = vec![
            Some(Ok(json!({"title": "A"}))),
            Some(Err(host_error())),
            Some(Ok(json!([
                {"id": 0, "title": "Chapter 1: A"},
                {"id": 1, "title": "Chapter 2: B"},
            ]))),
        ];
        let updates = chapter_updates(&plan.chapter_slots, &mut responses);
        assert_eq!(updates.len(), 4);
        assert!(updates[0].is_empty());
        assert!(updates[1].is_empty());
        assert!(updates[2].is_empty());
        assert_eq!(
            updates[3]
                .iter()
                .map(|update| update.number)
                .collect::<Vec<_>>(),
            [Some(2.0), Some(1.0)]
        );
    }

    #[test]
    fn popular_novels_are_ranked_in_site_order() {
        let rows = rows(&row_data(10)).expect("rows");
        let component = popular_shelf(rows, 1).expect("a shelf");
        let shelf = shelf(&component);
        assert_eq!(shelf.style, ShelfStyle::Ranked);
        assert_eq!(
            shelf.items.iter().map(|item| item.rank).collect::<Vec<_>>(),
            (1..=10).map(Some).collect::<Vec<_>>()
        );
        assert_eq!(shelf.items[0].entry.key(), "story-0");
        assert_eq!(
            shelf.listing.as_ref().map(|l| l.id.as_str()),
            Some("popular")
        );
    }

    #[test]
    fn latest_updates_keep_unenriched_novels_and_fall_back_to_posters() {
        let latest = rows(&row_data(4)).expect("rows");
        let updates = vec![
            recent_updates(&chapter_rows(&["Chapter 1: A"])),
            Vec::new(),
            recent_updates(&chapter_rows(&["Chapter 1: B", "Chapter 2: C"])),
        ];
        let component = latest_shelf(latest, updates).expect("a shelf");
        let updates_shelf = shelf(&component);
        assert_eq!(updates_shelf.style, ShelfStyle::Updates);
        assert_eq!(
            updates_shelf
                .items
                .iter()
                .map(|item| item.entry.key())
                .collect::<Vec<_>>(),
            ["story-0", "story-1", "story-2", "story-3"]
        );
        assert!(updates_shelf.items[1].updates.is_empty());
        assert_eq!(updates_shelf.items[2].updates.len(), 2);
        assert_eq!(updates_shelf.items[2].updates[0].number, Some(2.0));

        let latest = rows(&row_data(30)).expect("rows");
        let component = latest_shelf(latest, vec![Vec::new(); 8]).expect("a shelf");
        let shelf = shelf(&component);
        assert_eq!(shelf.style, ShelfStyle::Posters);
        assert_eq!(shelf.items.len(), 30);
        assert_eq!(
            shelf.listing.as_ref().map(|l| l.id.as_str()),
            Some("latest")
        );
    }

    #[test]
    fn tiles_cap_at_the_sdk_limit_by_dropping_the_smallest_genres() {
        let genres: Vec<Value> = (0..46)
            .map(|index| {
                json!({
                    "name": format!("Genre {index}"),
                    "slug": format!("genre-{index}"),
                    "count": index,
                })
            })
            .collect();
        let component = browse_tiles(&Value::Array(genres)).expect("tiles");
        let HomeComponentValue::Tiles(tiles) = &component.value else {
            panic!("expected tiles");
        };
        assert_eq!(tiles.len(), MAX_TILES);
        let titles: Vec<_> = tiles.iter().map(|tile| tile.title.as_str()).collect();
        assert_eq!(&titles[..2], ["Ongoing novels", "Completed novels"]);
        assert_eq!(titles[2], "Hot novels");
        assert_eq!(titles[3], "Genre 9");
        assert_eq!(titles[MAX_TILES - 1], "Genre 45");
        let LinkValue::Listing(last) = &tiles[MAX_TILES - 1].value else {
            panic!("expected a listing");
        };
        assert_eq!(last.id, "genre:genre-45");
        let layout = HomeLayout {
            components: vec![component],
        };
        validate_home(&layout).expect("the tiles validate");
    }

    #[test]
    fn tiles_skip_genres_that_cannot_form_a_listing() {
        let genres = json!([
            {"name": "Action", "slug": "action", "count": 3},
            {"name": "Odd", "slug": "../odd", "count": 3},
            {"name": " ", "slug": "blank", "count": 3},
            {"slug": "unnamed", "count": 3},
        ]);
        let component = browse_tiles(&genres).expect("tiles");
        let HomeComponentValue::Tiles(tiles) = &component.value else {
            panic!("expected tiles");
        };
        assert_eq!(tiles.len(), 4);
        assert_eq!(tiles[3].title, "Action");
        assert!(browse_tiles(&json!({"unexpected": []})).is_none());
    }

    #[test]
    fn the_home_validates_for_every_feature_negotiation() {
        let latest = rows(&row_data(24)).expect("rows");
        let updates = vec![recent_updates(&chapter_rows(&["Chapter 1: A", "Chapter 2: B"])); 4];
        let mut components = popular_components(rows(&row_data(10)).expect("rows"), true);
        components.extend(
            [
                latest_shelf(latest, updates),
                completed_shelf(rows(&row_data(24)).expect("rows")),
                browse_tiles(&json!([{"name": "Action", "slug": "action", "count": 1}])),
            ]
            .into_iter()
            .flatten(),
        );
        let home = HomeLayout { components };
        validate_home(&home).expect("the rich home validates");
        for bits in 0..=3 {
            let lowered = home
                .clone()
                .downgraded(HomeFeatures::from_bits_retain(bits));
            validate_home(&lowered).expect("each feature combination validates");
            assert_eq!(lowered.components.len(), 5);
            assert_eq!(
                matches!(lowered.components[0].value, HomeComponentValue::Featured(_)),
                bits & 1 != 0
            );
            assert_eq!(
                matches!(lowered.components[1].value, HomeComponentValue::Shelf(_)),
                bits & 2 != 0
            );
        }
    }
}
