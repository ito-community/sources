//! Pure builders for Atsumaru's featured titles, ranked shelves, updates and genre shortcuts.

use std::collections::{HashMap, HashSet};

use ito_rs::models::{
    HomeComponent, HomeComponentValue, LinkValue, Listing, MediaEntry,
    featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem},
    shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile},
};

use crate::models::{RecentChapter, Series, Term};
use crate::settings::{Rating, Section};

// Bound home startup enrichment; See All keeps the full paginated listings available.
pub const FEATURED_LIMIT: usize = 4;
pub const UPDATE_LIMIT: usize = 6;
const GENRE_PREFIX: &str = "genre:";

#[derive(Default)]
pub struct Extras {
    pub score: Option<f64>,
    pub summary: Option<String>,
    pub year: Option<i32>,
    pub chapters: Option<u32>,
    pub genre_ids: Vec<String>,
    pub origin: Option<String>,
}

pub struct Item {
    pub entry: MediaEntry,
    pub extras: Extras,
}

pub struct Loaded {
    pub items: Vec<Item>,
    pub has_next_page: bool,
}

impl Loaded {
    pub fn into_page(self) -> ito_rs::models::MediaPageResult {
        ito_rs::models::MediaPageResult {
            entries: self.items.into_iter().map(|item| item.entry).collect(),
            has_next_page: self.has_next_page,
        }
    }
}

pub fn style(section: &Section) -> ShelfStyle {
    match section.id {
        "home_updated" | "home_hot_updates" => ShelfStyle::Updates,
        "home_recently_added" | "home_hidden_gems" | "home_binge" | "home_polarizing" => {
            ShelfStyle::Posters
        }
        _ => ShelfStyle::Ranked,
    }
}

pub fn listing(section: &Section, title: &str) -> Listing {
    Listing {
        id: section.id.into(),
        name: title.into(),
        kind: 0,
    }
}

/// Zero means unrated on the site, not a review score of zero.
fn score(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value > 0.0 && *value <= 10.0)
}

pub fn featured(
    section: &Section,
    title: String,
    items: Vec<Item>,
    details: &HashMap<String, Series>,
    genres: &[Term],
) -> Option<HomeComponent> {
    let mut seen = HashSet::new();
    let items: Vec<FeaturedItem> = items
        .into_iter()
        .filter(|item| seen.insert((item.entry.kind(), item.entry.key().to_owned())))
        .take(FEATURED_LIMIT)
        .enumerate()
        .map(|(index, item)| {
            let detail = details.get(item.entry.key());
            let mut featured = FeaturedItem::new(item.entry).badge(
                FeaturedBadge::new(BadgeKind::Trending).rank(i32::try_from(index + 1).unwrap_or(1)),
            );
            if let Some(value) = score(
                detail
                    .and_then(|series| series.avg_rating)
                    .or(item.extras.score),
            ) {
                featured = featured.chip(FeaturedChip::rating(value, 10.0));
            }
            if let Some(year) = item.extras.year {
                featured = featured.chip(FeaturedChip::year(year));
            }
            if let Some(origin) = item.extras.origin {
                featured = featured.chip(FeaturedChip::format(crate::display_format(&origin)));
            }
            if let Some(count) = item.extras.chapters.filter(|count| *count > 0) {
                featured = featured.chip(FeaturedChip::units(count));
            }
            let summary = detail
                .and_then(|series| series.synopsis.as_deref())
                .or(item.extras.summary.as_deref());
            if let Some(summary) = summary {
                featured = featured.summary(short_summary(summary));
            }
            if let Some(banner) = detail
                .and_then(|series| series.banner.as_ref())
                .filter(|banner| {
                    banner
                        .aspect_ratio
                        .is_some_and(|ratio| ratio.is_finite() && ratio > 1.0)
                })
                .and_then(|banner| crate::links::image_url(&banner.url))
            {
                featured = featured.banner(banner);
            }
            if let Some(detail) = detail {
                for genre in &detail.genres {
                    featured = featured.chip(FeaturedChip::genre(&genre.name));
                }
            } else {
                for id in item.extras.genre_ids {
                    if let Some(genre) = genres.iter().find(|genre| genre.id == id) {
                        featured = featured.chip(FeaturedChip::genre(&genre.name));
                    }
                }
            }
            featured
        })
        .collect();
    (!items.is_empty()).then(|| HomeComponent {
        title: Some(title.clone()),
        subtitle: None,
        value: HomeComponentValue::Featured(Featured::new(items).listing(listing(section, &title))),
    })
}

fn short_summary(text: &str) -> String {
    let text = text.trim().replace("**", "");
    if text.len() <= 2_048 {
        return text;
    }
    let mut end = 2_045;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", text[..end].trim_end())
}

pub fn shelf(
    section: &Section,
    title: String,
    entries: Vec<Item>,
    updates: &HashMap<String, Vec<ShelfUpdate>>,
) -> Option<HomeComponent> {
    let style = style(section);
    let limit = if matches!(style, ShelfStyle::Updates) {
        UPDATE_LIMIT
    } else {
        50
    };
    let mut seen = HashSet::new();
    let items: Vec<ShelfItem> = entries
        .into_iter()
        .filter(|item| seen.insert((item.entry.kind(), item.entry.key().to_owned())))
        .take(limit)
        .enumerate()
        .map(|(index, item)| {
            let recent = updates.get(item.entry.key());
            let mut shelf = ShelfItem::new(item.entry);
            if matches!(style, ShelfStyle::Ranked) {
                shelf = shelf.rank(i32::try_from(index + 1).unwrap_or(1));
            }
            if let Some(score) = score(item.extras.score) {
                shelf = shelf.rating(score);
            }
            if let Some(recent) = recent {
                for update in recent {
                    shelf = shelf.update(update.clone());
                }
            }
            shelf
        })
        .collect();
    (!items.is_empty()).then(|| HomeComponent {
        title: Some(title.clone()),
        subtitle: None,
        value: HomeComponentValue::Shelf(
            Shelf::new(style, items).listing(listing(section, &title)),
        ),
    })
}

/// Each reading number appears once, using its most recently uploaded version. The endpoint is
/// highest-number-first; dates choose among uploads, then order the recent releases newest first.
pub fn recent_updates(chapters: Vec<RecentChapter>) -> Vec<ShelfUpdate> {
    let mut updates: Vec<ShelfUpdate> = Vec::new();
    for chapter in chapters {
        let number = chapter
            .number
            .filter(|number| number.is_finite() && (0.0..=1_000_000.0).contains(number));
        let title = chapter
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty());
        let date = chapter.created_at.and_then(|millis| {
            let seconds = millis / 1000.0;
            (seconds.is_finite() && seconds.abs() <= ito_rs::catalog::MAX_ABS_DATE)
                .then_some(seconds)
        });
        if number.is_none() && title.is_none() && date.is_none() {
            continue;
        }
        let mut update = ShelfUpdate::new();
        if let Some(number) = number {
            update = update.number(number);
        }
        if let Some(title) = title {
            update = update.title(title);
        }
        if let Some(date) = date {
            update = update.date(date);
        }
        if let Some(existing) = number.and_then(|number| {
            updates
                .iter_mut()
                .find(|update| update.number == Some(number))
        }) {
            if update.date > existing.date {
                *existing = update;
            }
        } else {
            updates.push(update);
        }
    }
    updates.sort_by(|a, b| {
        b.date
            .partial_cmp(&a.date)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.number
                    .partial_cmp(&a.number)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    updates.truncate(4);
    updates
}

pub fn series_updates(
    series: &mut Series,
    preferences: &crate::settings::ChapterPreferences,
) -> Vec<ShelfUpdate> {
    let chapters = std::mem::take(&mut series.chapters)
        .into_iter()
        .filter(|chapter| {
            let id = chapter.scanlation_manga_id.as_deref();
            let name = id
                .and_then(|id| series.scanlators.iter().find(|group| group.id == id))
                .map(|group| group.name.as_str());
            !preferences.hidden_scanlators.iter().any(|hidden| {
                id == Some(hidden.as_str())
                    || name.is_some_and(|name| crate::settings::same_name(name, hidden))
            })
        })
        .collect();
    let mut updates = recent_updates(chapters);
    if preferences.show_locked {
        let locked = crate::chapters::select_locked(
            std::mem::take(&mut series.locked_chapters),
            &[],
            &series.scanlators,
            preferences,
        );
        let mut added_locked = false;
        for chapter in locked {
            let mut update = ShelfUpdate::new().locked(true);
            if let Some(number) = chapter.number {
                update = update.number(number);
            }
            if let Some(title) = chapter.title {
                update = update.title(title);
            }
            // A readable copy of this chapter is more useful than a locked one.
            if !updates
                .iter()
                .any(|readable| readable.number == update.number)
            {
                updates.push(update);
                added_locked = true;
            }
        }
        if added_locked {
            // Stable sorting retains the date order of releases with equal numbers.
            updates.sort_by(|a, b| {
                b.number
                    .partial_cmp(&a.number)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            updates.truncate(4);
        }
    }
    updates
}

pub fn genre_id(listing: &str) -> Option<&str> {
    listing
        .strip_prefix(GENRE_PREFIX)
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
}

/// Genre names from the site's discovery menu; ids are resolved when a shortcut is opened.
pub fn tiles(ceiling: Rating) -> Option<HomeComponent> {
    const GENRES: &[&str] = &[
        "Action",
        "Adult",
        "Adventure",
        "Boys Love",
        "Comedy",
        "Drama",
        "Fantasy",
        "Girls Love",
        "Hentai",
        "Historical",
        "Horror",
        "Martial Arts",
        "Mystery",
        "Psychological",
        "Romance",
        "Sci-Fi",
        "Slice of Life",
        "Smut",
        "Supernatural",
        "Thriller",
        "Tragedy",
    ];
    let tiles: Vec<Tile> = GENRES
        .iter()
        .copied()
        .filter(|name| {
            ceiling == Rating::Pornographic || !matches!(*name, "Adult" | "Hentai" | "Smut")
        })
        .map(|name| {
            Tile::new(
                name,
                LinkValue::Listing(Listing {
                    id: format!("{GENRE_PREFIX}{name}"),
                    name: name.into(),
                    kind: 0,
                }),
            )
        })
        .collect();
    (!tiles.is_empty()).then(|| HomeComponent {
        title: Some("Genres".into()),
        subtitle: None,
        value: HomeComponentValue::Tiles(tiles),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Listed, settings};

    fn item(id: &str, medium: &str) -> Item {
        let document = serde_json::from_value(serde_json::json!({"id": id, "title": "Sakamoto Days", "medium": medium, "mbRating": 7.98, "releaseYear": 2020, "chapterCount": 284, "status":"Completed", "synopsis":"A legendary hitman retires.", "type":"Manga"})).unwrap();
        Listed::from_document(document, Rating::Safe).into_home()
    }

    #[test]
    fn builders_validate_mixed_media_and_lowered_layouts() {
        let mut components = Vec::new();
        components.extend(featured(
            settings::section("home_trending").unwrap(),
            "Trending".into(),
            vec![item("a", "Comic"), item("b", "Novel"), item("a", "Comic")],
            &HashMap::new(),
            &[],
        ));
        components.extend(shelf(
            settings::section("home_bookmarked").unwrap(),
            "Bookmarked".into(),
            vec![item("a", "Comic"), item("b", "Novel")],
            &HashMap::new(),
        ));
        let home = ito_rs::models::HomeLayout { components };
        ito_rs::catalog::validate_home(&home).unwrap();
        if let HomeComponentValue::Featured(featured) = &home.components[0].value {
            assert_eq!(featured.items.len(), 2);
            assert_eq!(featured.auto_advance, None);
            assert!(featured.items[0].banner.is_none());
            assert!(featured.items[0].summary.is_some());
            assert_eq!(featured.items[0].chips.len(), 4);
        } else {
            panic!("featured missing");
        }
        if let HomeComponentValue::Shelf(shelf) = &home.components[1].value {
            assert_eq!(shelf.items[1].rank, Some(2));
            assert_eq!(shelf.items[0].rating, Some(7.98));
            assert!(shelf.listing.is_some());
        } else {
            panic!("shelf missing");
        }
        ito_rs::catalog::validate_home(
            &home.downgraded(ito_rs::models::featured::HomeFeatures::NONE),
        )
        .unwrap();
    }

    #[test]
    fn tiles_keep_genre_names_and_respect_the_content_ceiling() {
        let component = tiles(Rating::Safe).unwrap();
        if let HomeComponentValue::Tiles(tiles) = component.value {
            assert!(tiles.iter().all(|tile| tile.title != "Hentai"));
            if let LinkValue::Listing(listing) = &tiles[0].value {
                assert_eq!(genre_id(&listing.id), Some("Action"));
            } else {
                panic!("listing missing");
            }
        } else {
            panic!("tiles missing");
        }
        assert!(genre_id("genre:\n").is_none());
    }
    #[test]
    fn locked_updates_use_real_page_fields_without_mistaking_unlock_time_for_upload_time() {
        let parse = || {
            serde_json::from_str::<crate::models::SeriesResponse>(r#"{"mangaPage":{"id":"s0fB","title":"TALKER","scanlators":[{"id":"vortex","name":"Vortex"}],"chapters":[{"number":12,"title":"Chapter 12","createdAt":1796056910692},{"number":11,"title":"Chapter 11","createdAt":1795859955297}],"lockedChapters":[{"scanlationMangaId":"vortex","title":"Chapter 13","number":13,"url":"https://vortexscans.org/series/talker/chapter-13","unlocksAt":1796457248901},{"scanlationMangaId":"vortex","title":"Chapter 12","number":12,"url":"https://vortexscans.org/series/talker/chapter-12","unlocksAt":null}]}}"#).unwrap().manga_page
        };
        let mut prefs = crate::settings::Preferences::parse(|_| None).chapters;
        let updates = series_updates(&mut parse(), &prefs);
        assert_eq!(updates.len(), 3);
        assert_eq!(updates[0].number, Some(13.0));
        assert!(updates[0].locked);
        assert_eq!(updates[0].date, None);
        assert!(!updates[1].locked);
        assert_eq!(updates[1].date, Some(1_796_056_910.692));
        prefs.show_locked = false;
        assert_eq!(series_updates(&mut parse(), &prefs).len(), 2);
    }

    #[test]
    fn real_landscape_banner_and_detail_genres_enrich_featured_without_changing_cover() {
        let series = serde_json::from_str::<crate::models::SeriesResponse>(r#"{"mangaPage":{"id":"v8Kbg","title":"Sakamoto Days","banner":{"url":"banners/v8Kbg.jpg","aspectRatio":4.75},"avgRating":7.98016142857143,"synopsis":"A retired hitman protects his family.","genres":[{"name":"Action"}]}}"#).unwrap().manga_page;
        let document = serde_json::from_str::<crate::models::SearchDocument>(r#"{"id":"v8Kbg","title":"Sakamoto Days","poster":"/static/posters/n6oo6UH4grMnLAow.jpg","medium":"Comic"}"#).unwrap();
        let entry = crate::Listed::from_document(document, Rating::Safe).into_home();
        let component = featured(
            crate::settings::section("home_trending").unwrap(),
            "Trending".into(),
            vec![entry],
            &HashMap::from([("v8Kbg".into(), series)]),
            &[],
        )
        .unwrap();
        let HomeComponentValue::Featured(featured) = component.value else {
            panic!("featured expected");
        };
        let item = &featured.items[0];
        assert_eq!(
            item.banner.as_deref(),
            Some("https://cdn.atsu.moe/static/banners/v8Kbg.jpg")
        );
        assert!(
            matches!(&item.entry, MediaEntry::Manga(manga) if manga.cover.as_deref() == Some("https://cdn.atsu.moe/static/posters/n6oo6UH4grMnLAow.jpg"))
        );
        assert!(
            item.chips
                .iter()
                .any(|chip| chip.text.as_deref() == Some("Action"))
        );
    }
    #[test]
    fn readable_updates_keep_date_order_when_no_locked_release_is_added() {
        let parse = || {
            serde_json::from_str::<crate::models::SeriesResponse>(
                r#"{"mangaPage":{"id":"s","title":"Series","chapters":[{"number":12,"createdAt":1000},{"number":11,"createdAt":2000}],"lockedChapters":[{"number":12}]}}"#,
            ).unwrap().manga_page
        };
        let mut prefs = crate::settings::Preferences::parse(|_| None).chapters;
        for show_locked in [true, false] {
            prefs.show_locked = show_locked;
            let updates = series_updates(&mut parse(), &prefs);
            assert_eq!(updates[0].number, Some(11.0));
            assert_eq!(updates[1].number, Some(12.0));
        }
    }

    #[test]
    fn featured_formats_are_normalized_and_zero_chapters_are_not_shown() {
        let mut entry = item("a", "Comic");
        entry.extras.origin = Some("Manwha".into());
        entry.extras.chapters = Some(0);
        let component = featured(
            settings::section("home_trending").unwrap(),
            "Trending".into(),
            vec![entry],
            &HashMap::new(),
            &[],
        )
        .unwrap();
        let layout = ito_rs::models::HomeLayout {
            components: vec![component],
        };
        ito_rs::catalog::validate_home(&layout).unwrap();
        let HomeComponentValue::Featured(featured) = &layout.components[0].value else {
            panic!("featured expected");
        };
        assert!(
            featured.items[0]
                .chips
                .iter()
                .any(|chip| chip.text.as_deref() == Some("Manhwa"))
        );
    }
}
