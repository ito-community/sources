//! The Siren Scans home page: a featured carousel above the shelves.

use std::collections::HashSet;

use ito_rs::Result;
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, Listing, MediaEntry,
    featured::{Featured, FeaturedChip, FeaturedItem},
};

use crate::cards;
use crate::entry::{self, Series};
use crate::http;
use crate::search;

const FEATURED_TITLE: &str = "Featured";
const FEATURED_LIMIT: usize = 20;
const FEATURED_AUTO_ADVANCE: f32 = 8.0;

const TRENDING_TITLE: &str = "Trending Now";
const MOST_REVIEWED_TITLE: &str = "Most Reviewed";
const MOST_REVIEWED_PATH: &str = "/?_most_reviewed=1&range=weekly";
const RECENTLY_UPDATED_TITLE: &str = "Recently Updated";
const RECENTLY_UPDATED_PATH: &str = "/?_ajax=recent-chapters&page=1";

/// The home layout: a featured carousel, then trending, most reviewed and recently updated shelves.
/// A section the site returns empty is left out.
pub fn home() -> Result<HomeLayout> {
    let novels = search::novel_slugs()?;
    let front = http::get("/")?;

    let mut components = Vec::new();
    components.extend(featured(&front, &novels));

    let trending = search::trending(&novels)?;
    components.extend(scroller(
        TRENDING_TITLE,
        trending,
        Some(Listing {
            id: search::TRENDING_ID.to_owned(),
            name: TRENDING_TITLE.to_owned(),
            kind: 0,
        }),
    ));

    let most_reviewed = cards::slide_cards(&http::get(MOST_REVIEWED_PATH)?);
    components.extend(scroller(
        MOST_REVIEWED_TITLE,
        shelf(most_reviewed, &novels),
        None,
    ));

    let recent = cards::recent_series(&http::get(RECENTLY_UPDATED_PATH)?);
    components.extend(scroller(
        RECENTLY_UPDATED_TITLE,
        shelf(recent, &novels),
        None,
    ));

    Ok(HomeLayout { components })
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

/// Entries for a plain shelf, typed as novels or comics.
fn shelf(series: Vec<Series>, novels: &HashSet<String>) -> Vec<MediaEntry> {
    entry::with_kinds(series, novels)
        .into_iter()
        .map(|series| entry::to_media_entry(series, None))
        .collect()
}

fn scroller(
    title: &str,
    entries: Vec<MediaEntry>,
    listing: Option<Listing>,
) -> Option<HomeComponent> {
    if entries.is_empty() {
        return None;
    }
    Some(HomeComponent {
        title: Some(title.to_owned()),
        subtitle: None,
        value: HomeComponentValue::MediaScroller(entries, listing),
    })
}
