//! The Siren Scans home page: a featured carousel above the shelves.

use std::collections::HashSet;

use ito_rs::Result;
use ito_rs::catalog::MAX_SHELF_ITEMS;
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing,
    featured::{Featured, FeaturedChip, FeaturedItem},
    shelf::{Shelf, ShelfItem, ShelfStyle, Tile},
};

use crate::cards;
use crate::entry::{self, Series};
use crate::http;
use crate::search;
use crate::settings;

const FEATURED_TITLE: &str = "Featured";
const FEATURED_LIMIT: usize = 20;
const FEATURED_AUTO_ADVANCE: f32 = 8.0;
const TRENDING_TITLE: &str = "Trending Now";
const MOST_REVIEWED_TITLE: &str = "Most Reviewed";
const MOST_REVIEWED_PATH: &str = "/?_most_reviewed=1&range=weekly";
const RECENTLY_UPDATED_TITLE: &str = "Recently Updated";
const RECENTLY_UPDATED_PATH: &str = "/?_ajax=recent-chapters&page=1";
const GENRE_TILES_TITLE: &str = "Browse by Genre";
const GENRE_LIMIT: usize = 40;

/// The home layout: featured content, ranked shelves, updates and curated genre tiles.
pub fn home() -> Result<HomeLayout> {
    let novels = search::novel_slugs()?;
    let front = http::get("/")?;
    let mut components = Vec::new();
    components.extend(featured(&front, &novels));
    // Ranked order is the sequence supplied by the site's trending endpoint, not a computed score.
    let trending = entry::with_kinds(
        cards::slide_cards(&http::get("/?_trending=1&range=weekly")?),
        &novels,
    );
    components.extend(shelf_component(
        TRENDING_TITLE,
        trending,
        ShelfStyle::Ranked,
        Some(Listing {
            id: search::TRENDING_ID.to_owned(),
            name: TRENDING_TITLE.to_owned(),
            kind: 0,
        }),
        true,
    ));
    let reviewed = entry::with_kinds(cards::slide_cards(&http::get(MOST_REVIEWED_PATH)?), &novels);
    components.extend(shelf_component(
        MOST_REVIEWED_TITLE,
        reviewed,
        ShelfStyle::Posters,
        None,
        false,
    ));
    let show_locked = settings::show_locked()?;
    let recent = entry::with_kinds(
        cards::recent_series(&http::get(RECENTLY_UPDATED_PATH)?, show_locked),
        &novels,
    );
    components.extend(shelf_component(
        RECENTLY_UPDATED_TITLE,
        recent,
        ShelfStyle::Updates,
        None,
        false,
    ));
    components.extend(genre_tiles());
    Ok(HomeLayout { components })
}

fn shelf_component(
    title: &str,
    series: Vec<Series>,
    style: ShelfStyle,
    listing: Option<Listing>,
    ranked: bool,
) -> Option<HomeComponent> {
    let items: Vec<ShelfItem> = series
        .into_iter()
        .take(MAX_SHELF_ITEMS)
        .enumerate()
        .map(|(index, mut series)| {
            let rank = i32::try_from(index + 1).ok();
            let rating = series.rating;
            let updates = std::mem::take(&mut series.updates);
            let mut item = ShelfItem::new(entry::to_media_entry(series, None));
            if ranked && let Some(rank) = rank {
                item = item.rank(rank);
            }
            if let Some(rating) = rating {
                item = item.rating(rating);
            }
            for update in updates {
                item = item.update(update);
            }
            item
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    let mut shelf = Shelf::new(style, items);
    if let Some(listing) = listing {
        shelf = shelf.listing(listing);
    }
    Some(HomeComponent {
        title: Some(title.to_owned()),
        subtitle: None,
        value: HomeComponentValue::Shelf(shelf),
    })
}

fn genre_tiles() -> Option<HomeComponent> {
    const GENRES: &[(&str, &str)] = &[
        ("Action", "action"),
        ("Adventure", "adventure"),
        ("Comedy", "comedy"),
        ("Drama", "drama"),
        ("Fantasy", "fantasy"),
        ("Romance", "romance"),
        ("Thriller", "thriller"),
        ("Historical", "historical"),
        ("Horror", "horror"),
        ("Mystery", "mystery"),
        ("Isekai", "isekai"),
        ("Reincarnation", "reincarnation"),
        ("Regression", "regression"),
        ("Revenge", "revenge"),
        ("School Life", "school life"),
        ("Slice of Life", "slice of life"),
        ("Supernatural", "supernatural"),
        ("Martial Arts", "martial arts"),
        ("Murim", "murim"),
        ("Age Gap", "age gap"),
        ("Manga", "manga"),
        ("Shoujo", "shoujo"),
        ("Shounen", "shounen"),
        ("Seinen", "seinen"),
        ("Josei", "josei"),
        ("Villainess", "villainess"),
        ("Royalty", "royalty"),
        ("Princess", "princess"),
        ("Contract Marriage", "contract marriage"),
        ("Childhood Friends", "childhood friends"),
        ("Cooking", "cooking"),
        ("Sports", "sports"),
        ("Survival", "survival"),
        ("System", "system"),
        ("Time Travel", "time travel"),
        ("Tragedy", "tragedy"),
        ("Psychological", "psychological"),
        ("Music", "music"),
        ("Showbiz", "showbiz"),
        ("Wuxia", "wuxia"),
    ];
    let tiles: Vec<Tile> = GENRES
        .iter()
        .take(GENRE_LIMIT)
        .map(|(label, tag)| {
            Tile::new(
                *label,
                LinkValue::Listing(Listing {
                    id: search::genre_listing_id(tag),
                    name: (*label).to_owned(),
                    kind: 0,
                }),
            )
        })
        .collect();
    (!tiles.is_empty()).then(|| HomeComponent {
        title: Some(GENRE_TILES_TITLE.to_owned()),
        subtitle: None,
        value: HomeComponentValue::Tiles(tiles),
    })
}

/// The featured carousel from the home slider, or `None` when the slider is empty.
fn featured(front: &str, novels: &HashSet<String>) -> Option<HomeComponent> {
    let items: Vec<FeaturedItem> = entry::with_kinds(cards::featured_cards(front), novels)
        .into_iter()
        .take(FEATURED_LIMIT)
        .map(featured_item)
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(HomeComponent {
        title: Some(FEATURED_TITLE.to_owned()),
        subtitle: None,
        value: HomeComponentValue::Featured(
            Featured::new(items).auto_advance(FEATURED_AUTO_ADVANCE),
        ),
    })
}

fn featured_item(series: Series) -> FeaturedItem {
    let summary = series.synopsis.clone();
    let genres = series.genres.clone();
    let mut item = FeaturedItem::new(entry::to_media_entry(series, None));
    if let Some(summary) = summary {
        item = item.summary(summary);
    }
    for genre in genres {
        item = item.chip(FeaturedChip::genre(genre));
    }
    item
}

#[cfg(test)]
mod tests {
    use ito_rs::catalog::{MAX_SHELF_ITEMS, validate_home};
    use ito_rs::models::{
        HomeComponentValue, HomeLayout, LinkValue, MediaKind, featured::HomeFeatures,
        shelf::ShelfUpdate,
    };

    use super::*;
    use crate::tags::TAGS;

    fn series(count: usize) -> Vec<Series> {
        (0..count)
            .map(|index| {
                Series::new(
                    format!("series-{index}"),
                    format!("Series {index}"),
                    MediaKind::Manga,
                )
            })
            .collect()
    }

    #[test]
    fn shelves_cap_items_and_rank_within_the_catalog_limit() {
        let component = shelf_component(
            TRENDING_TITLE,
            series(MAX_SHELF_ITEMS + 10),
            ShelfStyle::Ranked,
            None,
            true,
        )
        .expect("a non-empty shelf");
        let HomeComponentValue::Shelf(shelf) = component.value else {
            panic!("expected a shelf");
        };
        assert_eq!(shelf.items.len(), MAX_SHELF_ITEMS);
        let ranks: Vec<i32> = shelf.items.iter().filter_map(|item| item.rank).collect();
        let expected: Vec<i32> =
            (1..=i32::try_from(MAX_SHELF_ITEMS).expect("the cap fits in i32")).collect();
        assert_eq!(ranks, expected);
    }

    #[test]
    fn home_layout_validates_for_hosts_with_and_without_shelves() {
        let home = HomeLayout {
            components: [
                shelf_component(TRENDING_TITLE, series(3), ShelfStyle::Ranked, None, true),
                genre_tiles(),
            ]
            .into_iter()
            .flatten()
            .collect(),
        };
        validate_home(&home).expect("the home layout validates");

        let lowered = home.downgraded(HomeFeatures::NONE);
        validate_home(&lowered).expect("the layout lowered for a host without shelves validates");
        assert!(lowered.components.iter().all(|component| !matches!(
            component.value,
            HomeComponentValue::Shelf(_) | HomeComponentValue::Tiles(_)
        )));
    }

    #[test]
    fn shelf_items_carry_recent_updates_newest_first_with_locks() {
        let mut recent = Series::new("one".to_owned(), "One".to_owned(), MediaKind::Manga);
        recent.updates = vec![
            ShelfUpdate::new()
                .number(18.0)
                .title("Chapter 18")
                .date(1_795_971_291.0)
                .locked(true),
            ShelfUpdate::new()
                .number(17.0)
                .title("Chapter 17")
                .locked(false),
        ];
        let component = shelf_component(
            RECENTLY_UPDATED_TITLE,
            vec![recent],
            ShelfStyle::Updates,
            None,
            false,
        )
        .expect("a non-empty shelf");
        let home = HomeLayout {
            components: vec![component],
        };
        validate_home(&home).expect("the shelf with updates validates");
        let HomeComponentValue::Shelf(shelf) = &home.components[0].value else {
            panic!("expected a shelf");
        };
        let updates = &shelf.items[0].updates;
        let numbers: Vec<_> = updates.iter().map(|update| update.number).collect();
        assert_eq!(numbers, [Some(18.0), Some(17.0)]);
        let locked: Vec<_> = updates.iter().map(|update| update.locked).collect();
        assert_eq!(locked, [true, false]);
        assert_eq!(updates[0].date, Some(1_795_971_291.0));
        validate_home(&home.downgraded(HomeFeatures::NONE))
            .expect("the layout lowered for a host without shelves validates");
    }

    #[test]
    fn genre_tiles_link_only_to_known_site_tags() {
        let component = genre_tiles().expect("genre tiles");
        let HomeComponentValue::Tiles(tiles) = component.value else {
            panic!("expected tiles");
        };
        assert!(!tiles.is_empty());
        for tile in tiles {
            let LinkValue::Listing(listing) = tile.value else {
                panic!("expected a listing link");
            };
            assert!(
                TAGS.iter()
                    .any(|tag| search::genre_listing_id(tag) == listing.id),
                "{} links to an unknown site tag",
                tile.title
            );
        }
    }
}
