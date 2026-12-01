//! API-backed spotlights, rankings, uploads and taxonomy shortcuts.

use std::collections::HashSet;

use crate::api::{self, Gallery, ListItem, Tag};
use crate::controls;
use crate::gallery::{self, View};
use crate::query::{self, SearchParts, Sort};
use ito_rs::models::featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem};
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
};
use ito_rs::{Error, Result};

// Cold home: three searches, one detail read for each of the first ENRICHED_ITEMS
// Featured and New uploads rows, and one tag catalog read. That is twelve requests
// against the public 20/minute limit. Rows past ENRICHED_ITEMS use their listing
// card and cost no further request.
const ENRICHED_ITEMS: usize = 4;
const FEATURED_ITEMS: usize = 12;
const UPLOAD_ITEMS: usize = 20;
const RANKED_ITEMS: usize = 25;
// Languages and categories are small stable sets, listed from the language
// preference and these observed values instead of a catalog read on every home.
const KNOWN_LANGUAGES: [&str; 3] = ["japanese", "chinese", "english"];
const KNOWN_CATEGORIES: [&str; 2] = ["doujinshi", "manga"];

pub fn home() -> Result<HomeLayout> {
    let parts = controls::browse_parts()?;
    let view = controls::view()?;
    let mut components = Vec::new();
    let mut failure = None;
    for (title, sort, style) in [
        ("Popular today", Sort::PopularToday, None),
        (
            "Popular this week",
            Sort::PopularWeek,
            Some(ShelfStyle::Ranked),
        ),
        ("New uploads", Sort::Date, Some(ShelfStyle::Updates)),
    ] {
        match api::search(&parts.build(), 1, sort) {
            Ok(page) => {
                let limit = match style {
                    None => FEATURED_ITEMS,
                    Some(ShelfStyle::Ranked) => RANKED_ITEMS,
                    Some(_) => UPLOAD_ITEMS,
                };
                let rows = eligible(&page.result, limit);
                let details = if style == Some(ShelfStyle::Ranked) {
                    Vec::new()
                } else {
                    api::gallery_batch(
                        &rows
                            .iter()
                            .take(ENRICHED_ITEMS)
                            .map(|(_, row)| row.id)
                            .collect::<Vec<_>>(),
                    )
                };
                let component = match style {
                    None => featured(&rows, &details, &view),
                    Some(style) => shelf(title, sort, style, &rows, &details, &view),
                };
                components.extend(component);
            }
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    // Without any shelf there is nothing to show, whatever the taxonomy returns.
    if components.is_empty() {
        return Err(
            failure.unwrap_or_else(|| Error::Server("nhentai returned no galleries".into()))
        );
    }
    // Taxonomy is optional: a catalog failure must not take down successful shelves.
    components.extend(fixed_tiles(
        "Languages",
        "language",
        parts
            .languages
            .iter()
            .map(String::as_str)
            .chain(KNOWN_LANGUAGES),
    ));
    components.extend(fixed_tiles("Categories", "category", KNOWN_CATEGORIES));
    if let Ok(page) = api::tags_by_type("tag", 1, 25) {
        components.extend(taxonomy("Tags", "tag", &page.result, &parts.excluded_tags));
    }
    components.push(shortcuts());
    Ok(HomeLayout { components })
}

fn eligible(items: &[ListItem], limit: usize) -> Vec<(i32, &ListItem)> {
    let mut seen = HashSet::new();
    items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            if !gallery::is_listed(item) || !seen.insert(item.id) {
                return None;
            }
            Some(((index + 1) as i32, item))
        })
        .take(limit)
        .collect()
}

fn entry(
    item: &ListItem,
    detail: Option<&Gallery>,
    view: &View,
) -> Option<ito_rs::models::manga::Manga> {
    let mut manga = match detail {
        // A detail proving a gallery is excluded must never fall back to its card.
        Some(detail) => gallery::detail(detail, view).ok()?,
        None => gallery::list_item(item, view)?,
    };
    manga.chapters = None;
    manga.catalog = None;
    Some(manga)
}

fn featured(
    rows: &[(i32, &ListItem)],
    details: &[Option<Gallery>],
    view: &View,
) -> Option<HomeComponent> {
    let items = rows
        .iter()
        .enumerate()
        .filter_map(|(index, (rank, row))| {
            let detail = details.get(index).and_then(Option::as_ref);
            let manga = entry(row, detail, view)?;
            let summary = manga.description.clone();
            let mut item = FeaturedItem::new(MediaEntry::Manga(manga))
                .badge(FeaturedBadge::new(BadgeKind::Trending).rank(*rank));
            if let Some(summary) = summary {
                item = item.summary(summary);
            }
            if row.num_pages > 0 {
                item = item.chip(FeaturedChip::text(format!("{} pages", row.num_pages)));
            }
            if let Some(detail) = detail {
                for tag in detail
                    .tags
                    .iter()
                    .filter(|tag| tag.kind == "category")
                    .take(1)
                {
                    item = item.chip(FeaturedChip::format(&tag.name));
                }
                for tag in detail
                    .tags
                    .iter()
                    .filter(|tag| tag.kind == "language" && !query::is_meta_language(&tag.name))
                    .take(1)
                {
                    item = item.chip(FeaturedChip::text(&tag.name));
                }
                for tag in detail
                    .tags
                    .iter()
                    .filter(|tag| tag.kind == "tag" && !query::is_blocked_name(&tag.name))
                    .take(3)
                {
                    item = item.chip(FeaturedChip::genre(&tag.name));
                }
            }
            Some(item)
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    Some(component(
        "Popular today",
        HomeComponentValue::Featured(
            Featured::new(items).listing(listing("popular-today", "Popular today")),
        ),
    ))
}

fn shelf(
    title: &str,
    sort: Sort,
    style: ShelfStyle,
    rows: &[(i32, &ListItem)],
    details: &[Option<Gallery>],
    view: &View,
) -> Option<HomeComponent> {
    let items = rows
        .iter()
        .enumerate()
        .filter_map(|(index, (rank, row))| {
            let detail = details.get(index).and_then(Option::as_ref);
            let manga = entry(row, detail, view)?;
            let mut item = ShelfItem::new(MediaEntry::Manga(manga));
            if style == ShelfStyle::Ranked {
                item = item.rank(*rank);
            }
            if row.num_favorites > 0 {
                item = item.caption(format!("{} favorites", row.num_favorites));
            }
            if style == ShelfStyle::Updates {
                let mut update = ShelfUpdate::new().number(1.0);
                if row.num_pages > 0 {
                    update = update.title(format!("{} pages", row.num_pages));
                }
                if let Some(detail) = detail {
                    update = update.date(detail.upload_date as f64);
                }
                item = item.update(update);
            }
            Some(item)
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    Some(component(
        title,
        HomeComponentValue::Shelf(Shelf::new(style, items).listing(listing(
            if sort == Sort::Date {
                "latest"
            } else {
                sort.as_str()
            },
            title,
        ))),
    ))
}

fn is_excluded(name: &str, excluded: &[String]) -> bool {
    let name = name.trim().to_lowercase();
    excluded.iter().any(|tag| tag.trim().to_lowercase() == name)
}

fn tile_allowed(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.contains('|')
        && !query::is_blocked_name(name)
        && !query::is_meta_language(name)
}

fn tile(kind: &str, name: &str) -> Tile {
    Tile::new(
        name,
        LinkValue::Listing(listing(&format!("tag:{kind}:{name}"), name)),
    )
}

/// Tiles from catalog rows. Tags the user blocked are dropped, case-insensitively.
fn taxonomy(title: &str, kind: &str, tags: &[Tag], excluded: &[String]) -> Option<HomeComponent> {
    let mut seen = HashSet::new();
    let tiles = tags
        .iter()
        .filter(|tag| {
            tag.kind == kind
                && !query::is_blocked_id(tag.id)
                && tile_allowed(&tag.name)
                && !(kind == "tag" && is_excluded(&tag.name, excluded))
                && seen.insert(tag.id)
        })
        .take(8)
        .map(|tag| tile(kind, &tag.name))
        .collect::<Vec<_>>();
    (!tiles.is_empty()).then(|| component(title, HomeComponentValue::Tiles(tiles)))
}

/// Tiles from names already known, in order, without repeats.
fn fixed_tiles<'a>(
    title: &str,
    kind: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Option<HomeComponent> {
    let mut seen = HashSet::new();
    let tiles = names
        .into_iter()
        .map(str::trim)
        .filter(|name| tile_allowed(name) && seen.insert(name.to_lowercase()))
        .take(8)
        .map(|name| tile(kind, name))
        .collect::<Vec<_>>();
    (!tiles.is_empty()).then(|| component(title, HomeComponentValue::Tiles(tiles)))
}

pub fn apply_tile(id: &str, parts: &mut SearchParts) -> Result<()> {
    let (kind, name) = id
        .strip_prefix("tag:")
        .and_then(|id| id.split_once(':'))
        .ok_or_else(|| Error::NotFound("Unknown listing".into()))?;
    if name.is_empty()
        || name.len() > 64
        || query::is_blocked_name(name)
        || (kind == "tag" && is_excluded(name, &parts.excluded_tags))
    {
        return Err(Error::NotFound("Unknown listing".into()));
    }
    match kind {
        // A language shortcut replaces the default language rather than contradicting it.
        "language" => parts.languages = vec![name.into()],
        "category" => parts.categories.push(name.into()),
        "tag" => parts.tags.push(name.into()),
        _ => return Err(Error::NotFound("Unknown listing".into())),
    }
    Ok(())
}

fn shortcuts() -> HomeComponent {
    component(
        "Browse",
        HomeComponentValue::Tiles(
            [
                ("Popular this month", "popular-month"),
                ("Popular all time", "popular"),
                ("Latest", "latest"),
                ("Random", "random"),
                ("Favorites", "favorites"),
            ]
            .into_iter()
            .map(|(title, id)| Tile::new(title, LinkValue::Listing(listing(id, title))))
            .collect(),
        ),
    )
}

fn listing(id: &str, title: &str) -> Listing {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gallery::TitlePreference;
    use ito_rs::catalog::validate_home;
    use ito_rs::models::featured::HomeFeatures;

    fn view() -> View {
        View {
            title: TitlePreference::English,
            server: 1,
        }
    }

    // Trimmed fields from the public v2 popular and detail responses, 2026-11-30.
    fn row() -> ListItem {
        serde_json::from_str(r#"{"id":701409,"thumbnail":"galleries/4365242/thumb.webp","num_pages":61,"num_favorites":13318,"tag_ids":[12227,33172],"blacklisted":false}"#).unwrap()
    }
    fn detail() -> Gallery {
        serde_json::from_str(r#"{"id":701409,"title":{},"cover":{"path":"galleries/4365242/cover.webp.webp"},"upload_date":1795989696,"num_pages":61,"num_favorites":13318,"tags":[{"id":12227,"type":"language","name":"english","count":1},{"id":33172,"type":"category","name":"doujinshi","count":1}]}"#).unwrap()
    }

    #[test]
    fn enriched_and_fallback_layouts_validate_without_fabricated_art_or_ratings() {
        let row = row();
        let rows = vec![(1, &row)];
        for details in [vec![Some(detail())], vec![None]] {
            let hero = featured(&rows, &details, &view()).unwrap();
            let HomeComponentValue::Featured(value) = &hero.value else {
                panic!("featured");
            };
            assert!(value.auto_advance.is_none());
            assert!(value.items[0].banner.is_none());
            assert!(!value.items[0].chips.iter().any(|chip| matches!(
                chip.kind,
                ito_rs::models::featured::ChipKind::Rating
                    | ito_rs::models::featured::ChipKind::Year
            )));
            let home = HomeLayout {
                components: vec![
                    hero,
                    shelf(
                        "New uploads",
                        Sort::Date,
                        ShelfStyle::Updates,
                        &rows,
                        &details,
                        &view(),
                    )
                    .unwrap(),
                    shortcuts(),
                ],
            };
            validate_home(&home).unwrap();
            validate_home(&home.downgraded(HomeFeatures::NONE)).unwrap();
        }
    }

    #[test]
    fn upload_timestamp_and_single_gallery_unit_survive_enrichment() {
        let row = row();
        let component = shelf(
            "New uploads",
            Sort::Date,
            ShelfStyle::Updates,
            &[(1, &row)],
            &[Some(detail())],
            &view(),
        )
        .unwrap();
        let HomeComponentValue::Shelf(shelf) = component.value else {
            panic!("shelf");
        };
        assert_eq!(shelf.items[0].updates.len(), 1);
        assert_eq!(shelf.items[0].updates[0].date, Some(1795989696.0));
        assert_eq!(shelf.items[0].updates[0].title.as_deref(), Some("61 pages"));
        assert_eq!(shelf.listing.unwrap().id, "latest");
    }

    #[test]
    fn exclusion_deduplication_and_original_ranks_survive() {
        let mut blocked = row();
        blocked.id = 1;
        blocked.tag_ids.push(query::BLOCKED_TAG_IDS[0]);
        let items = vec![blocked, row(), row()];
        let rows = eligible(&items, 25);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 2);
        let mut detail = detail();
        detail.tags.push(Tag {
            id: query::BLOCKED_TAG_IDS[0],
            kind: "tag".into(),
            name: "lolicon".into(),
            count: 1,
        });
        assert!(featured(&rows, &[Some(detail)], &view()).is_none());
    }

    #[test]
    fn taxonomy_tiles_replace_language_and_keep_permanent_exclusions() {
        let mut parts = SearchParts::browse(&["japanese".into()], &[], "");
        apply_tile("tag:language:english", &mut parts).unwrap();
        assert_eq!(parts.languages, ["english"]);
        assert!(
            parts
                .build()
                .ends_with("-tag:\"lolicon\" -tag:\"shotacon\"")
        );
        assert!(apply_tile("tag:tag:lolicon", &mut parts).is_err());
        assert!(apply_tile("tag:unknown:test", &mut parts).is_err());
        let tags = detail().tags;
        let home = HomeLayout {
            components: vec![taxonomy("Languages", "language", &tags, &[]).unwrap()],
        };
        validate_home(&home).unwrap();
    }

    #[test]
    fn blocked_tags_are_dropped_from_tiles_and_rejected_by_shortcuts() {
        let tag = |id, name: &str| Tag {
            id,
            kind: "tag".into(),
            name: name.into(),
            count: 1,
        };
        let tags = [tag(1, "Yaoi"), tag(2, "big breasts"), tag(3, "glasses")];
        let blocked = vec![" yaoi ".to_owned(), "GLASSES".to_owned()];
        let component = taxonomy("Tags", "tag", &tags, &blocked).unwrap();
        let HomeComponentValue::Tiles(tiles) = component.value else {
            panic!("tiles");
        };
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].title, "big breasts");
        assert!(taxonomy("Tags", "tag", &tags[..1], &blocked).is_none());

        let mut parts = SearchParts::browse(&[], &blocked, "");
        assert!(matches!(
            apply_tile("tag:tag:YAOI", &mut parts),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            apply_tile("tag:tag:glasses", &mut parts),
            Err(Error::NotFound(_))
        ));
        assert!(parts.tags.is_empty());
        apply_tile("tag:tag:big breasts", &mut parts).unwrap();
        assert_eq!(parts.tags, ["big breasts"]);
    }

    #[test]
    fn fixed_tiles_keep_preference_first_without_repeats_or_meta_languages() {
        let names = ["English", "translated", " ", "japanese", "english"];
        let component = fixed_tiles("Languages", "language", names).unwrap();
        let HomeComponentValue::Tiles(tiles) = component.value else {
            panic!("tiles");
        };
        let titles: Vec<_> = tiles.iter().map(|tile| tile.title.as_str()).collect();
        assert_eq!(titles, ["English", "japanese"]);
    }
}
