//! Home sections use the structured data already embedded in the public home page.
use crate::{ORIGIN, SIZE, chapter_date, html, invalid, locked, manga, rsc, search, string, text};
use ito_rs::Result;
use ito_rs::catalog::MAX_SHELF_TEXT_BYTES;
use ito_rs::models::featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem};
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry, MediaPageResult,
};
use serde_json::Value;
use std::collections::HashSet;

fn target(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}

fn rows(document: &str, field: &str) -> Result<Vec<Value>> {
    let value = rsc::field(document, field)?;
    let value = if field == "todayPosts" {
        &value["data"]["posts"]
    } else {
        &value
    };
    let mut seen = HashSet::new();
    Ok(value
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|v| text(v, "seriesType") != "NOVEL" && v["isNovel"].as_bool() != Some(true))
        .filter(|v| seen.insert(text(v, "slug")))
        .cloned()
        .collect())
}

fn featured(v: &Value) -> Result<FeaturedItem> {
    let mut entry = manga(v)?;
    let summary = entry.description.take();
    let genres = entry.tags.clone().unwrap_or_default();
    let mut item = FeaturedItem::new(MediaEntry::Manga(entry));
    if let Some(summary) = summary {
        item = item.summary(summary);
    }
    // The live style-6 slider deliberately disables autoplay. Its portrait fallback is not a banner.
    if let Some(banner) = string(v, "banner") {
        item = item.banner(banner);
    }
    if let Some(format) = string(v, "seriesType") {
        item = item.chip(FeaturedChip::format(format_label(&format)));
    }
    if let Some(rating) = v["averageRating"].as_f64() {
        item = item.chip(FeaturedChip::rating(rating, 10.0));
    }
    if let Some(year) = v["releaseYear"]
        .as_i64()
        .and_then(|y| i32::try_from(y).ok())
    {
        item = item.chip(FeaturedChip::year(year));
    }
    if let Some(count) = v["_count"]["chapters"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
    {
        item = item.chip(FeaturedChip::units(count));
    }
    if v["isNew"].as_bool() == Some(true) {
        item = item.badge(FeaturedBadge::new(BadgeKind::New));
    }
    for genre in genres {
        item = item.chip(FeaturedChip::genre(genre));
    }
    Ok(item)
}

fn shelf_item(v: &Value, show_locked: bool) -> Result<ShelfItem> {
    let mut item = ShelfItem::new(MediaEntry::Manga(manga(v)?));
    if let Some(rating) = v["averageRating"].as_f64() {
        item = item.rating(rating);
    }
    let mut chapters: Vec<_> = v["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| show_locked || !locked(v))
        .collect();
    chapters.sort_by(|a, b| {
        b["number"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["number"].as_f64().unwrap_or(0.0))
    });
    let mut seen = HashSet::new();
    for chapter in chapters
        .into_iter()
        .filter(|v| seen.insert(text(v, "slug")))
        .take(4)
    {
        let mut update = ShelfUpdate::new().locked(locked(chapter));
        if let Some(number) = chapter["number"].as_f64() {
            update = update.number(number);
        }
        if let Some(title) = string(chapter, "title") {
            update = update.title(title);
        }
        if let Some(date) = chapter_date(chapter) {
            update = update.date(date);
        }
        item = item.update(update);
    }
    Ok(item)
}

// Genre names beyond the host text contract are dropped before dedupe so they cannot take a tile slot.
fn genre_names<'a>(values: impl IntoIterator<Item = &'a Value>) -> Vec<(u64, String)> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .flat_map(|v| v["genres"].as_array().into_iter().flatten())
        .filter_map(|g| Some((g["id"].as_u64()?, string(g, "name")?)))
        .filter(|(_, name)| name.len() <= MAX_SHELF_TEXT_BYTES)
        .filter(|(id, _)| seen.insert(*id))
        .take(40)
        .collect()
}

fn format_label(series_type: &str) -> String {
    let lower = series_type.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn build(document: &str, show_locked: bool) -> Result<HomeLayout> {
    let hero = rows(document, "combinedSliderPosts")?;
    let pinned = rows(document, "pinnedPosts")?;
    let latest = rows(document, "latestMangaPosts")?;
    let popular = rows(document, "todayPosts")?;
    let mut components = Vec::new();
    if !hero.is_empty() {
        components.push(HomeComponent {
            title: Some("Featured".into()),
            subtitle: None,
            value: HomeComponentValue::Featured(
                Featured::new(hero.iter().take(20).map(featured).collect::<Result<_>>()?)
                    .listing(target("home:combinedSliderPosts", "Featured")),
            ),
        });
    }
    for (values, style, id, title) in [
        (
            &popular,
            ShelfStyle::Ranked,
            "home:todayPosts",
            "Popular Today",
        ),
        (
            &pinned,
            ShelfStyle::Posters,
            "home:pinnedPosts",
            "Pinned Series",
        ),
        (
            &latest,
            ShelfStyle::Updates,
            "latestUpdate",
            "Latest Releases",
        ),
    ] {
        let items = values
            .iter()
            .take(40)
            .enumerate()
            .map(|(i, v)| {
                let item = shelf_item(v, show_locked)?;
                Ok(if style == ShelfStyle::Ranked {
                    item.rank(i as i32 + 1)
                } else {
                    item
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if !items.is_empty() {
            components.push(HomeComponent {
                title: Some(title.into()),
                subtitle: None,
                value: HomeComponentValue::Shelf(
                    Shelf::new(style, items).listing(target(id, title)),
                ),
            });
        }
    }
    let tiles = genre_names(hero.iter().chain(&pinned).chain(&latest))
        .into_iter()
        .map(|(id, name)| {
            Tile::new(
                &name,
                LinkValue::Listing(target(&format!("genre:{id}"), &name)),
            )
        })
        .collect::<Vec<_>>();
    if !tiles.is_empty() {
        components.push(HomeComponent {
            title: Some("Genres".into()),
            subtitle: None,
            value: HomeComponentValue::Tiles(tiles),
        });
    }
    Ok(HomeLayout { components })
}

pub fn listing(id: &str, page: i32) -> Result<MediaPageResult> {
    if let Some(field) = id.strip_prefix("home:") {
        if !matches!(field, "combinedSliderPosts" | "pinnedPosts" | "todayPosts") {
            return Err(invalid());
        }
        let entries = rows(&html(ORIGIN)?, field)?;
        let skip = (page.max(1) as usize - 1).saturating_mul(SIZE as usize);
        let has_next_page = entries.len() > skip.saturating_add(SIZE as usize);
        return Ok(MediaPageResult {
            entries: entries
                .iter()
                .skip(skip)
                .take(SIZE as usize)
                .map(|v| manga(v).map(MediaEntry::Manga))
                .collect::<Result<_>>()?,
            has_next_page,
        });
    }
    if let Some(genre) = id.strip_prefix("genre:") {
        return search::genre(genre, page);
    }
    crate::browse("", page, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn captured_home_preserves_hero_and_paid_update_metadata() {
        let home = build(include_str!("fixtures/home-route.txt"), true).expect("captured home");
        ito_rs::catalog::validate_home(&home).expect("valid rich home");
        let HomeComponentValue::Featured(hero) = &home.components[0].value else {
            panic!("featured");
        };
        assert_eq!(hero.items[0].entry.key(), "omniscient-reader");
        assert!(
            hero.items[0]
                .summary
                .as_ref()
                .is_some_and(|s| s.contains("Dokja"))
        );
        assert!(hero.auto_advance.is_none());
        let HomeComponentValue::Shelf(updates) = &home.components[3].value else {
            panic!("updates");
        };
        assert_eq!(updates.items[0].updates[0].number, Some(19.0));
        assert!(updates.items[0].updates[0].date.is_some());
        assert!(updates.items[1].updates.iter().any(|u| u.locked));
        let free = build(include_str!("fixtures/home-route.txt"), false).expect("free home");
        let HomeComponentValue::Shelf(updates) = &free.components[3].value else {
            panic!("updates");
        };
        assert!(
            updates
                .items
                .iter()
                .flat_map(|i| &i.updates)
                .all(|u| !u.locked)
        );
    }

    #[test]
    fn oversized_genre_names_do_not_take_a_tile_slot() {
        let post = json!({"genres": [
            {"id": 1, "name": "é".repeat(33)},
            {"id": 1, "name": "Action"},
            {"id": 2, "name": "é".repeat(32)}
        ]});
        assert_eq!(
            genre_names(&[post]),
            vec![(1, "Action".to_owned()), (2, "é".repeat(32))]
        );
    }

    #[test]
    fn featured_format_chip_text_is_capitalised() {
        assert_eq!(format_label("MANHWA"), "Manhwa");
        assert_eq!(format_label("MANGA"), "Manga");
    }
}
