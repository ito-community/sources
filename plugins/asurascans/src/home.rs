//! The home page's hero, trending comics, recent chapters and browse shortcuts.
use crate::{
    astro, helpers, search,
    series::{self, Series},
    settings, text, time,
};
use ito_rs::catalog::{MAX_FEATURED_ITEMS, MAX_SHELF_ITEMS, MAX_SHELF_UPDATES, MAX_SUMMARY_BYTES};
use ito_rs::models::featured::{Featured, FeaturedChip, FeaturedItem};
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{HomeComponent, HomeComponentValue, HomeLayout, LinkValue, MediaEntry};
use ito_rs::{Error, Result};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub fn home() -> Result<HomeLayout> {
    let response = helpers::page_request(helpers::BASE_URL).send()?;
    helpers::check_response(response.status, &response.body)?;
    let html = std::str::from_utf8(&response.body).map_err(|_| series::malformed())?;
    let layout = build(html, settings::show_locked()?);
    if layout.components.len() <= 1 {
        return Err(Error::Host(
            "Asura Scans returned a home page without its comics".into(),
        ));
    }
    Ok(layout)
}

fn items(props: &Value) -> Vec<Series> {
    props["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect()
}

/// Each section is independent: an absent or changed island does not discard other good sections.
fn build(html: &str, show_locked: bool) -> HomeLayout {
    let mut components = Vec::new();
    if let Some(props) = astro::props(html, "HeroCarouselEmbla").first() {
        let mut seen = HashSet::new();
        let featured = items(props)
            .into_iter()
            .filter(|item| seen.insert(item.slug.clone()))
            .take(MAX_FEATURED_ITEMS)
            .map(featured_item)
            .collect::<Vec<_>>();
        if !featured.is_empty() {
            // The site's Embla carousel only responds to dragging/buttons; it has no autoplay.
            components.push(HomeComponent {
                title: None,
                subtitle: None,
                value: HomeComponentValue::Featured(Featured::new(featured)),
            });
        }
    }
    let mut trending_keys = HashSet::new();
    for props in astro::props(html, "TrendingSection") {
        // The second instance is Trending Novels, which this manga-only source cannot open.
        if props["allHref"]
            .as_str()
            .is_none_or(|url| !url.contains("comics"))
        {
            continue;
        }
        let series = items(&props);
        trending_keys.extend(series.iter().map(|series| series.slug.clone()));
        let title = props["title"].as_str().unwrap_or("Trending Comics");
        components.extend(ranked(
            title,
            series,
            Some(search::target("browse", "All Comics")),
        ));
    }
    if let Some(props) = astro::props(html, "LatestUpdates").first()
        && props["mode"].as_str() == Some("comics")
    {
        let chapters = props["chapters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| serde_json::from_value::<UpdateRow>(row.clone()).ok())
            .collect();
        let updates = update_items(chapters, show_locked);
        if !updates.is_empty() {
            components.push(HomeComponent {
                title: Some("Latest Updates".into()),
                subtitle: None,
                value: HomeComponentValue::Shelf(
                    Shelf::new(ShelfStyle::Updates, updates)
                        .listing(search::target("latest", "Latest Updates")),
                ),
            });
        }
    }
    if let Some(props) = astro::props(html, "PopularSidebar").first() {
        let popular = items(props);
        // The sidebar is often nearly identical to Trending Comics (8 of its 10 titles on the
        // observed page). Keep a distinct popular row only when it contributes a different list.
        let overlap = popular
            .iter()
            .filter(|item| trending_keys.contains(&item.slug))
            .count();
        if overlap * 3 < popular.len() * 2 {
            components.extend(ranked("Popular", popular, None));
        }
        components.extend(editor_pick(&props["editorsPick"]));
    }
    let tiles = search::GENRES
        .iter()
        .map(|(slug, label)| {
            Tile::new(
                *label,
                LinkValue::Listing(search::target(&format!("genre:{slug}"), label)),
            )
        })
        .collect();
    components.push(HomeComponent {
        title: Some("Genres".into()),
        subtitle: None,
        value: HomeComponentValue::Tiles(tiles),
    });
    HomeLayout { components }
}

fn editor_pick(value: &Value) -> Option<HomeComponent> {
    let series: Series = serde_json::from_value(value.clone()).ok()?;
    Some(HomeComponent {
        title: Some("Editor's Pick".into()),
        subtitle: None,
        value: HomeComponentValue::Shelf(Shelf::new(
            ShelfStyle::Posters,
            vec![ShelfItem::new(MediaEntry::Manga(series.into_manga()))],
        )),
    })
}

fn featured_item(mut series: Series) -> FeaturedItem {
    let banner = series.banner.take();
    let summary = series
        .description
        .as_deref()
        .map(text::html_to_text)
        .map(|text| text::clamp_bytes(&text, MAX_SUMMARY_BYTES));
    let rating = series.rating;
    let year = series.release_year;
    let format = series.format.take();
    let count = series.chapter_count;
    let genres: Vec<String> = series
        .genres
        .iter()
        .take(2)
        .map(|genre| genre.name.clone())
        .collect();
    let mut item = FeaturedItem::new(MediaEntry::Manga(series.into_manga()));
    if let Some(banner) = banner {
        item = item.banner(banner);
    }
    if let Some(summary) = summary {
        item = item.summary(summary);
    }
    if let Some(rating) = rating.filter(|score| *score > 0.0) {
        item = item.chip(FeaturedChip::rating(rating, 10.0));
    }
    if let Some(year) = year {
        item = item.chip(FeaturedChip::year(year));
    }
    if let Some(format) = format {
        let label = match format.as_str() {
            "manhwa" => "Manhwa".to_owned(),
            "manga" => "Manga".to_owned(),
            "manhua" => "Manhua".to_owned(),
            "mangatoon" => "Mangatoon".to_owned(),
            _ => format,
        };
        item = item.chip(FeaturedChip::format(label));
    }
    if let Some(count) = count {
        item = item.chip(FeaturedChip::units(count));
    }
    for genre in genres {
        item = item.chip(FeaturedChip::genre(genre));
    }
    item
}

fn ranked(
    title: &str,
    series: Vec<Series>,
    listing: Option<ito_rs::models::Listing>,
) -> Option<HomeComponent> {
    let mut seen = HashSet::new();
    let items = series
        .into_iter()
        .filter(|item| seen.insert(item.slug.clone()))
        .take(MAX_SHELF_ITEMS)
        .enumerate()
        .map(|(index, series)| {
            let rating = series.rating;
            let mut item =
                ShelfItem::new(MediaEntry::Manga(series.into_manga())).rank((index + 1) as i32);
            if let Some(rating) = rating.filter(|score| *score > 0.0) {
                item = item.rating(rating);
            }
            item
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    let mut shelf = Shelf::new(ShelfStyle::Ranked, items);
    if let Some(listing) = listing {
        shelf = shelf.listing(listing);
    }
    Some(HomeComponent {
        title: Some(title.into()),
        subtitle: None,
        value: HomeComponentValue::Shelf(shelf),
    })
}

#[derive(Debug, Deserialize)]
struct UpdateRow {
    id: i64,
    number: Option<f64>,
    title: Option<String>,
    published_at: Option<String>,
    comic_name: String,
    comic_slug: String,
    comic_public_url: Option<String>,
    comic_cover: Option<String>,
    #[serde(default)]
    is_premium: bool,
    is_pinned: Option<bool>,
}

fn update_items(rows: Vec<UpdateRow>, show_locked: bool) -> Vec<ShelfItem> {
    struct Group {
        manga: ito_rs::models::manga::Manga,
        pinned: bool,
        updates: Vec<(i64, ShelfUpdate)>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut indices = HashMap::new();
    for row in rows {
        if !show_locked && row.is_premium {
            continue;
        }
        let index = *indices.entry(row.comic_slug.clone()).or_insert_with(|| {
            let index = groups.len();
            let manga = Series {
                slug: row.comic_slug,
                title: row.comic_name,
                cover: row.comic_cover,
                public_url: row.comic_public_url,
                banner: None,
                description: None,
                status: None,
                format: None,
                author: None,
                artist: None,
                rating: None,
                release_year: None,
                chapter_count: None,
                genres: Vec::new(),
            }
            .into_manga();
            groups.push(Group {
                manga,
                pinned: row.is_pinned.unwrap_or(false),
                updates: Vec::new(),
            });
            index
        });
        let mut update = ShelfUpdate::new().locked(row.is_premium);
        if let Some(number) = row.number {
            update = update.number(number);
        }
        if let Some(title) = row.title {
            update = update.title(title);
        }
        if let Some(date) = row.published_at.as_deref().and_then(time::parse_iso) {
            update = update.date(date);
        }
        groups[index].updates.push((row.id, update));
    }
    for group in &mut groups {
        group.updates.sort_by(|a, b| {
            b.1.date
                .partial_cmp(&a.1.date)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut seen = HashSet::new();
        group.updates.retain(|(id, _)| seen.insert(*id));
        group.updates.truncate(MAX_SHELF_UPDATES);
    }
    groups.sort_by(|a, b| {
        b.pinned.cmp(&a.pinned).then_with(|| {
            let latest = |group: &Group| group.updates.first().and_then(|(_, update)| update.date);
            latest(b)
                .partial_cmp(&latest(a))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    groups
        .into_iter()
        .take(20)
        .map(|group| {
            let mut item = ShelfItem::new(MediaEntry::Manga(group.manga));
            for (_, update) in group.updates {
                item = item.update(update);
            }
            item
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::catalog::validate_home;
    use ito_rs::models::featured::HomeFeatures;

    #[test]
    fn the_sidebar_editor_pick_is_a_curated_poster_not_a_fake_rank() {
        let value =
            serde_json::from_str(include_str!("fixtures/editor_pick.json")).expect("editor pick");
        let component = editor_pick(&value).expect("curated poster");
        let layout = HomeLayout {
            components: vec![component],
        };
        validate_home(&layout).expect("editor pick validates");
        let HomeComponentValue::Shelf(shelf) = &layout.components[0].value else {
            panic!("poster shelf")
        };
        assert_eq!(shelf.items[0].entry.key(), "space-cheon-ma-3077");
        assert!(matches!(shelf.style, ShelfStyle::Posters));
        assert_eq!(shelf.items[0].rank, None);
    }

    #[test]
    fn real_home_uses_banners_only_when_present_and_never_autoplays() {
        let layout = build(include_str!("fixtures/home_islands.html"), true);
        validate_home(&layout).expect("native featured/shelf layout");
        validate_home(&layout.clone().downgraded(HomeFeatures::NONE)).expect("legacy lowering");
        let HomeComponentValue::Featured(featured) = &layout.components[0].value else {
            panic!("featured first")
        };
        assert_eq!(featured.items.len(), 4);
        assert_eq!(featured.auto_advance, None);
        assert_eq!(featured.items[0].banner, None);
        assert!(
            featured.items[1]
                .banner
                .as_ref()
                .is_some_and(|url| url.contains("/banners/"))
        );
        assert!(featured.items[0].summary.as_ref().is_some_and(|summary| {
            summary.contains("Morita Eisuke") && !summary.contains("<strong>")
        }));
        assert!(
            featured.items[1]
                .chips
                .iter()
                .any(|chip| chip.number == Some(9.6))
        );
        assert_eq!(
            layout
                .components
                .iter()
                .filter(|c| c.title.as_deref() == Some("Trending Novels"))
                .count(),
            0
        );
        // The weekly sidebar contributes only one new title in this trimmed real fixture.
        assert!(
            !layout
                .components
                .iter()
                .any(|c| c.title.as_deref() == Some("Popular"))
        );
        let HomeComponentValue::Shelf(trending) = &layout.components[1].value else {
            panic!("ranked shelf")
        };
        assert_eq!(trending.items[0].rank, Some(1));
        assert_eq!(
            trending.listing.as_ref().expect("All Comics target").id,
            "browse"
        );
    }

    #[test]
    fn updates_merge_sort_and_hide_locked_chapters_without_losing_free_ones() {
        let html = include_str!("fixtures/home_islands.html");
        let layout = build(html, true);
        let HomeComponentValue::Shelf(shelf) = &layout.components[2].value else {
            panic!("updates shelf")
        };
        assert_eq!(shelf.items.len(), 6);
        let item = shelf
            .items
            .iter()
            .find(|item| item.entry.key() == "absolute-regression")
            .expect("absolute regression");
        assert_eq!(
            item.updates.iter().map(|u| u.number).collect::<Vec<_>>(),
            vec![Some(130.0), Some(129.0), Some(128.0)]
        );
        assert!(item.updates[0].locked);
        assert!(item.updates[0].date.is_some());
        assert_eq!(
            shelf.items[0].entry.key(),
            "the-heavenly-demon-wrecks-the-tower",
            "pinned first"
        );
        let hidden = build(html, false);
        validate_home(&hidden).expect("filtered home");
        let HomeComponentValue::Shelf(shelf) = &hidden.components[2].value else {
            panic!("updates shelf")
        };
        assert!(
            shelf
                .items
                .iter()
                .flat_map(|i| &i.updates)
                .all(|u| !u.locked)
        );
        let item = shelf
            .items
            .iter()
            .find(|item| item.entry.key() == "absolute-regression")
            .expect("free chapters kept");
        assert_eq!(item.updates[0].number, Some(129.0));
    }

    #[test]
    fn shuffled_duplicate_updates_are_sorted_deduplicated_and_capped() {
        let mut row = serde_json::json!({"id":1,"number":1,"comic_name":"Overgeared","comic_slug":"overgeared","published_at":"2026-11-10T00:00:00Z"});
        let mut rows = Vec::new();
        for n in [1, 5, 3, 2, 4, 5] {
            row["id"] = Value::from(n);
            row["number"] = Value::from(n);
            row["published_at"] = Value::from(format!("2026-11-{:02}T00:00:00Z", n + 10));
            rows.push(serde_json::from_value(row.clone()).expect("row"));
        }
        let items = update_items(rows, true);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0]
                .updates
                .iter()
                .map(|u| u.number)
                .collect::<Vec<_>>(),
            vec![Some(5.0), Some(4.0), Some(3.0), Some(2.0)]
        );
    }
}
