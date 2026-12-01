use std::collections::HashSet;

use ito_rs::Result;
use ito_rs::models::featured::{
    BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem, HomeFeatures,
};
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
};
use ito_rs::net::{NetResponse, Request};

use crate::search::{Genre, OptionsResponse};
use crate::{
    ApiDetailsResponse, ApiManga, ApiResponse, api_request, apply_details, decode_api,
    hot_updates_request, manga_from_api, top_titles_request,
};

/// Genres kept out of the home page tiles. Search filters still offer them.
const HIDDEN_HOME_GENRES: [&str; 2] = ["Adult", "Hentai"];

fn component(title: &str, value: HomeComponentValue) -> HomeComponent {
    HomeComponent {
        title: Some(title.into()),
        subtitle: None,
        value,
    }
}

pub fn listing(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}

pub fn unique(items: Vec<ApiManga>, limit: usize) -> Vec<ApiManga> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.hid.clone()))
        .take(limit)
        .collect()
}

/// Keeps a successful result, or records its error as the first failure seen.
fn keep<T>(result: Result<T>, first_error: &mut Option<ito_rs::Error>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            first_error.get_or_insert(error);
            None
        }
    }
}

/// Decodes one title list. A failed section is empty and its error is recorded.
fn items(response: Result<NetResponse>, first_error: &mut Option<ito_rs::Error>) -> Vec<ApiManga> {
    keep(
        response.and_then(decode_api::<ApiResponse<ApiManga>>),
        first_error,
    )
    .map(|page| page.items)
    .unwrap_or_default()
}

/// Returns the assembled layout. A failure is reported only when no section loaded.
fn finish(
    components: Vec<HomeComponent>,
    first_error: Option<ito_rs::Error>,
) -> Result<HomeLayout> {
    match first_error {
        Some(error) if components.is_empty() => Err(error),
        _ => Ok(HomeLayout { components }),
    }
}

/// Builds the home page in two round trips. The trending windows, hot updates and the
/// Featured source list go first. Featured details, the new releases and the genre list
/// follow. Featured details are fetched only when the host can show Featured; otherwise the
/// spotlight is built from the feed alone and the host downgrades it.
pub fn home(features: HomeFeatures) -> Result<HomeLayout> {
    let first_requests = [
        top_titles_request(1, 8),
        top_titles_request(7, 20),
        top_titles_request(30, 20),
        hot_updates_request(1),
    ];
    let mut first = Request::send_all(&first_requests).into_iter();
    let mut next_first = || {
        first
            .next()
            .expect("send_all returns one result per request")
    };
    let mut first_error = None;
    let daily = unique(items(next_first(), &mut first_error), 4);
    let week = items(next_first(), &mut first_error);
    let month = items(next_first(), &mut first_error);
    let updates = unique(items(next_first(), &mut first_error), 12);

    let mut second_requests: Vec<Request> = Vec::new();
    let want_details = features.contains(HomeFeatures::FEATURED);
    if want_details {
        second_requests.extend(
            daily
                .iter()
                .map(|item| api_request(&format!("/titles/{}", item.hid), &mut [])),
        );
    }
    second_requests.push(api_request(
        "/titles",
        &mut [
            ("order[created_at]", "desc".into()),
            ("limit", "12".into()),
            ("page", "1".into()),
        ],
    ));
    second_requests.push(api_request("/filter-options", &mut []));
    let mut second = Request::send_all(&second_requests).into_iter();
    let mut next_second = || {
        second
            .next()
            .expect("send_all returns one result per request")
    };

    let mut featured = Vec::new();
    for (index, item) in daily.into_iter().enumerate() {
        let detail = if want_details {
            keep(
                next_second().and_then(decode_api::<ApiDetailsResponse>),
                &mut first_error,
            )
            .map(|d| d.data)
        } else {
            None
        };
        featured.push(spotlight(item, detail, index as i32 + 1));
    }
    let new = items(next_second(), &mut first_error);
    let options = keep(
        next_second().and_then(decode_api::<OptionsResponse>),
        &mut first_error,
    );

    let mut components = Vec::new();
    if !featured.is_empty() {
        components.push(component(
            "Trending Today",
            HomeComponentValue::Featured(Featured::new(featured)),
        ));
    }
    components.extend(posters(
        "Trending This Week",
        week,
        ShelfStyle::Ranked,
        Some(listing("top:7", "Trending This Week")),
    ));
    components.extend(posters(
        "Trending This Month",
        month,
        ShelfStyle::Ranked,
        Some(listing("top:30", "Trending This Month")),
    ));
    let update_items: Vec<ShelfItem> = updates.into_iter().map(updated).collect();
    if !update_items.is_empty() {
        components.push(component(
            "Recently Updated",
            HomeComponentValue::Shelf(
                Shelf::new(ShelfStyle::Updates, update_items)
                    .listing(listing("hot", "Recently Updated")),
            ),
        ));
    }
    components.extend(posters(
        "New Releases",
        new,
        ShelfStyle::Posters,
        Some(listing("new", "New Releases")),
    ));
    if let Some(options) = options {
        let tiles = genre_tiles(options.data.genres);
        if !tiles.is_empty() {
            components.push(component("Genres", HomeComponentValue::Tiles(tiles)));
        }
    }
    finish(components, first_error)
}

fn genre_tiles(genres: Vec<Genre>) -> Vec<Tile> {
    genres
        .into_iter()
        .filter(|genre| {
            !HIDDEN_HOME_GENRES
                .iter()
                .any(|hidden| genre.name.eq_ignore_ascii_case(hidden))
        })
        .take(40)
        .map(|genre| {
            Tile::new(
                &genre.name,
                LinkValue::Listing(listing(&format!("genre:{}", genre.id), &genre.name)),
            )
        })
        .collect()
}

/// Turns the site's format slug into display text, such as `manhua` into `Manhua`.
fn format_label(slug: &str) -> String {
    let text = slug.replace('_', " ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn spotlight(item: ApiManga, detail: Option<crate::ApiMangaDetails>, rank: i32) -> FeaturedItem {
    let year = detail.as_ref().and_then(|d| d.year).or(item.year);
    let format = detail
        .as_ref()
        .and_then(|d| d.manga_type.clone())
        .or_else(|| item.manga_type.clone());
    let rating = detail.as_ref().and_then(|d| d.rating);
    let mut manga = manga_from_api(item);
    if let Some(detail) = detail {
        apply_details(&mut manga, detail);
    }
    let summary = manga.description.clone();
    let genres = manga.tags.clone().unwrap_or_default();
    let mut featured = FeaturedItem::new(MediaEntry::Manga(manga))
        .badge(FeaturedBadge::new(BadgeKind::Trending).rank(rank));
    if let Some(summary) = summary {
        featured = featured.summary(summary);
    }
    if let Some(year) = year {
        featured = featured.chip(FeaturedChip::year(year));
    }
    if let Some(rating) = rating {
        featured = featured.chip(FeaturedChip::rating(rating, 10.0));
    }
    if let Some(format) = format {
        featured = featured.chip(FeaturedChip::format(format_label(&format)));
    }
    for genre in genres.into_iter().take(2) {
        featured = featured.chip(FeaturedChip::genre(genre));
    }
    featured
}

fn posters(
    title: &str,
    series: Vec<ApiManga>,
    style: ShelfStyle,
    target: Option<Listing>,
) -> Option<HomeComponent> {
    let items: Vec<ShelfItem> = unique(series, 30)
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let item = ShelfItem::new(MediaEntry::Manga(manga_from_api(item)));
            if style == ShelfStyle::Ranked {
                item.rank(index as i32 + 1)
            } else {
                item
            }
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    let mut shelf = Shelf::new(style, items);
    if let Some(target) = target {
        shelf = shelf.listing(target);
    }
    Some(component(title, HomeComponentValue::Shelf(shelf)))
}

/// One recently updated title. The feed's latest chapter is the only update shown.
fn updated(item: ApiManga) -> ShelfItem {
    let latest = item.latest_chapter;
    let caption = item.chapter_updated_at.clone();
    let mut result = ShelfItem::new(MediaEntry::Manga(manga_from_api(item)));
    if let Some(caption) = caption {
        result = result.caption(caption);
    }
    if let Some(number) = latest {
        result = result.update(ShelfUpdate::new().number(number));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::catalog::validate_home;

    #[test]
    fn spotlight_enrichment_and_failure_fallback_validate() {
        let items: ApiResponse<ApiManga> =
            serde_json::from_str(include_str!("../fixtures/top.json")).unwrap();
        let mut items = items.items.into_iter();
        let detail: ApiDetailsResponse =
            serde_json::from_str(include_str!("../fixtures/details.json")).unwrap();
        let enriched = spotlight(items.next().unwrap(), Some(detail.data), 1);
        assert!(enriched.summary.is_some());
        assert!(enriched.chips.iter().any(|chip| chip.number == Some(7.5)));
        let fallback = spotlight(items.next().unwrap(), None, 2);
        assert!(fallback.summary.is_none());
        assert!(fallback.banner.is_none());
        let featured = Featured::new(vec![enriched, fallback]);
        assert!(featured.auto_advance.is_none());
        validate_home(&HomeLayout {
            components: vec![component(
                "Trending Today",
                HomeComponentValue::Featured(featured),
            )],
        })
        .unwrap();
    }

    #[test]
    fn format_chip_text_is_capitalised_for_display() {
        assert_eq!(format_label("manhua"), "Manhua");
        assert_eq!(format_label("one_shot"), "One shot");
        assert_eq!(format_label(""), "");
    }

    #[test]
    fn updates_show_the_feed_latest_chapter() {
        let page: ApiResponse<ApiManga> =
            serde_json::from_str(include_str!("../fixtures/top.json")).unwrap();
        let latest = page.items[0]
            .latest_chapter
            .expect("fixture has a latest chapter");
        let item = updated(page.items[0].clone());
        assert_eq!(item.updates.len(), 1);
        assert_eq!(item.updates[0].number, Some(latest));
        let shelf = Shelf::new(ShelfStyle::Updates, vec![item]);
        validate_home(&HomeLayout {
            components: vec![component("Updates", HomeComponentValue::Shelf(shelf))],
        })
        .unwrap();
    }

    #[test]
    fn home_genre_tiles_hide_adult_genres_only() {
        let options: OptionsResponse =
            serde_json::from_str(include_str!("../fixtures/filter-options.json")).unwrap();
        let genres = options.data.genres;
        assert!(genres.iter().any(|genre| genre.name == "Hentai"));
        let tiles = genre_tiles(genres);
        assert!(!tiles.is_empty());
        assert!(
            !tiles
                .iter()
                .any(|tile| tile.title == "Adult" || tile.title == "Hentai")
        );
    }

    #[test]
    fn section_failures_are_reported_only_when_nothing_loaded() {
        let failure = || ito_rs::Error::Host("section failed".to_string());
        assert!(finish(Vec::new(), Some(failure())).is_err());
        let loaded = vec![component("Genres", HomeComponentValue::Tiles(Vec::new()))];
        assert_eq!(finish(loaded, Some(failure())).unwrap().components.len(), 1);
        assert!(finish(Vec::new(), None).unwrap().components.is_empty());
    }

    #[test]
    fn ranked_rows_use_feed_order_not_global_rank() {
        let page: ApiResponse<ApiManga> =
            serde_json::from_str(include_str!("../fixtures/top.json")).unwrap();
        let mut items = page.items;
        items.push(items[0].clone());
        let row = posters("Trending", items, ShelfStyle::Ranked, None).unwrap();
        let HomeComponentValue::Shelf(shelf) = &row.value else {
            panic!("expected shelf")
        };
        assert_eq!(shelf.items.len(), 2);
        assert_eq!(shelf.items[0].rank, Some(1));
        assert_eq!(shelf.items[1].rank, Some(2));
        validate_home(&HomeLayout {
            components: vec![row],
        })
        .unwrap();
    }
}
