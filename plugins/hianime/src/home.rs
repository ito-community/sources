//! Home components from HiAnime's server-rendered spotlight, charts and genre navigation.

use crate::{
    BASE_URL,
    http::{self, GetRequest, Transport, Upstream},
    markup, parse,
};
use ito_rs::{
    Error, Result,
    models::{
        HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
        anime::{Anime, Episode},
        featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem},
        shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile},
    },
};
use std::collections::HashSet;

/// A compact update preview: at most two four-request SDK batches before home is ready.
const UPDATE_PREVIEW_LIMIT: usize = 8;

fn block<'a>(html: &'a str, class: &str) -> Option<markup::Element<'a>> {
    markup::next_element(html, "*", |tag| tag.has_class(class))
}
fn text(html: &str, class: &str) -> Option<String> {
    block(html, class)
        .map(|e| markup::text(e.inner))
        .filter(|s| !s.is_empty())
}
fn entry(html: &str) -> Option<Anime> {
    let mut cursor = html;
    let key = loop {
        let link = markup::next_element(cursor, "a", |_| true)?;
        cursor = link.after;
        if let Some(key) = link
            .tag
            .attr("href")
            .and_then(|s| parse::site_path(&s))
            .filter(|s| parse::is_details_path(s))
        {
            break key;
        }
    };
    let name = block(html, "hk-spot__title");
    let title = parse::card_title(name.map_or(html, |e| e.inner)).or_else(|| {
        block(html, "hk-dual")
            .map(|e| markup::text(e.inner))
            .filter(|s| !s.is_empty())
    })?;
    let cover = markup::next_element(html, "img", |_| true)
        .and_then(|e| e.tag.attr("src"))
        .filter(|s| s.contains("/images/poster/"))
        .map(|s| parse::absolute_url(&s));
    Some(parse::anime(key, title, cover))
}
fn component(title: &str, value: HomeComponentValue) -> HomeComponent {
    HomeComponent {
        title: Some(title.into()),
        subtitle: None,
        value,
    }
}
fn listing(path: &str, title: &str) -> Listing {
    Listing {
        id: path.trim_start_matches('/').into(),
        name: title.into(),
        kind: 0,
    }
}
pub fn listing_path(id: &str) -> Option<&str> {
    if matches!(
        id,
        "most-popular"
            | "top-airing"
            | "updates"
            | "new-releases"
            | "top-upcoming"
            | "most-favorite"
            | "completed"
    ) || id
        .strip_prefix("genre/")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
    {
        Some(id)
    } else {
        None
    }
}
fn target(html: &str, title: &str) -> Option<Listing> {
    let href = block(html, "hk-more")
        .or_else(|| {
            block(html, "hk-fresh__more").and_then(|e| markup::next_element(e.inner, "a", |_| true))
        })?
        .tag
        .attr("href")?;
    let path = parse::site_path(&href)?;
    listing_path(path.trim_start_matches('/'))?;
    Some(listing(&path, title))
}
fn shelf(
    title: &str,
    style: ShelfStyle,
    items: Vec<ShelfItem>,
    target: Option<Listing>,
) -> Option<HomeComponent> {
    let mut seen = HashSet::new();
    let items: Vec<_> = items
        .into_iter()
        .filter(|item| seen.insert(item.entry.key().to_owned()))
        .take(50)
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
fn cards(html: &str) -> Vec<ShelfItem> {
    let mut cursor = html;
    let mut items = Vec::new();
    while let Some(card) = markup::next_element(cursor, "article", |t| t.has_class("hk-tile")) {
        cursor = card.after;
        if let Some(anime) = parse::card_anime(card.inner) {
            let mut item = ShelfItem::new(MediaEntry::Anime(anime));
            if let Some(score) = text(card.inner, "hk-tile__score").and_then(|s| s.parse().ok()) {
                item = item.rating(score);
            }
            items.push(item);
        }
    }
    items
}
pub fn build(html: &str) -> Result<HomeLayout> {
    let mut components = Vec::new();
    let mut cursor = html;
    let mut featured = Vec::new();
    while let Some(slide) =
        markup::next_element(cursor, "article", |t| t.has_class("hk-spot__slide"))
    {
        cursor = slide.after;
        let Some(mut anime) = entry(slide.inner) else {
            continue;
        };
        let image = markup::next_element(slide.inner, "img", |_| true);
        // The slide's background fallback points to its real portrait, not the backdrop.
        anime.cover = image
            .and_then(|e| e.tag.attr("data-hk-alt"))
            .map(|s| parse::absolute_url(&s))
            .or(anime.cover);
        let mut item = FeaturedItem::new(MediaEntry::Anime(anime));
        if let Some(src) = image
            .and_then(|e| e.tag.attr("src"))
            .filter(|s| s.contains("/images/backdrops/"))
        {
            item = item.banner(parse::absolute_url(&src));
        }
        if let Some(summary) = text(slide.inner, "hk-spot__text") {
            item = item.summary(summary);
        }
        if let Some(rank) = text(slide.inner, "hk-spot__kicker")
            .and_then(|s| s.strip_prefix('#')?.split_whitespace().next()?.parse().ok())
        {
            item = item.badge(
                FeaturedBadge::new(BadgeKind::Custom)
                    .label("Spotlight")
                    .rank(rank),
            );
        }
        if let Some(kind) = text(slide.inner, "hk-tag--line") {
            item = item.chip(FeaturedChip::format(kind));
        }
        if let Some(meta) = block(slide.inner, "hk-spot__meta") {
            let mut year_cursor = meta.inner;
            while let Some(year_element) =
                markup::next_element(year_cursor, "span", |tag| tag.attr("class").is_none())
            {
                year_cursor = year_element.after;
                if let Ok(year) = markup::text(year_element.inner).parse::<i32>()
                    && (1800..=2200).contains(&year)
                {
                    item = item.chip(FeaturedChip::year(year));
                    break;
                }
            }
        }
        if let Some(score) = text(slide.inner, "hk-score").and_then(|s| s.parse().ok()) {
            item = item.chip(FeaturedChip::rating(score, 10.0));
        }
        for (class, label) in [("hk-tag--sub", "Sub"), ("hk-tag--dub", "Dub")] {
            if let Some(count) = text(slide.inner, class) {
                item = item.chip(FeaturedChip::text(format!("{label} {count}")));
            }
        }
        featured.push(item);
    }
    if !featured.is_empty() {
        // main.js advances the site's spotlight every 6500ms.
        components.push(component(
            "Spotlight",
            HomeComponentValue::Featured(
                Featured::new(featured.into_iter().take(20).collect()).auto_advance(6.5),
            ),
        ));
    }
    if let Some(top) = block(html, "hk-top10__track") {
        let mut cursor = top.inner;
        let mut items = Vec::new();
        while let Some(row) = markup::next_element(cursor, "li", |t| t.has_class("hk-top10__item"))
        {
            cursor = row.after;
            if let Some(anime) = entry(row.inner) {
                let mut item = ShelfItem::new(MediaEntry::Anime(anime));
                if let Some(rank) = text(row.inner, "hk-top10__n").and_then(|s| s.parse().ok()) {
                    item = item.rank(rank);
                }
                items.push(item);
            }
        }
        components.extend(shelf("Top 10 today", ShelfStyle::Ranked, items, None));
    }
    for (id, title, style) in [
        ("hk-fp-eps", "New episodes", ShelfStyle::Updates),
        ("hk-fp-add", "Just added", ShelfStyle::Posters),
        ("hk-fp-soon", "Coming soon", ShelfStyle::Posters),
        ("hk-bp-air", "Top airing", ShelfStyle::Ranked),
        ("hk-bp-pop", "Most popular", ShelfStyle::Ranked),
        ("hk-bp-fav", "Most favorite", ShelfStyle::Ranked),
        ("hk-bp-done", "Just completed", ShelfStyle::Posters),
    ] {
        let Some(panel) =
            markup::next_element(html, "div", |t| t.attr("id").as_deref() == Some(id))
        else {
            continue;
        };
        let mut items = cards(panel.inner);
        let mut cursor = panel.inner;
        while let Some(row) = markup::next_element(cursor, "div", |t| t.has_class("hk-rank")) {
            cursor = row.after;
            if let Some(anime) = entry(row.inner) {
                let mut item = ShelfItem::new(MediaEntry::Anime(anime));
                if let Some(rank) = text(row.inner, "hk-rank__n").and_then(|s| s.parse().ok()) {
                    item = item.rank(rank);
                }
                items.push(item);
            }
        }
        if style == ShelfStyle::Updates {
            items.truncate(UPDATE_PREVIEW_LIMIT);
        }
        components.extend(shelf(title, style, items, target(panel.inner, title)));
    }
    // Fan favourites repeats Most popular's entries and See all target, so omit it.
    if let Some(genres) = block(html, "hk-moods") {
        let mut tiles = Vec::new();
        let mut cursor = genres.inner;
        while let Some(link) = markup::next_element(cursor, "a", |t| t.has_class("hk-chip")) {
            cursor = link.after;
            let Some(path) = link.tag.attr("href").and_then(|s| parse::site_path(&s)) else {
                continue;
            };
            if !path.starts_with("/genre/") || listing_path(path.trim_start_matches('/')).is_none()
            {
                continue;
            }
            let title = markup::text(link.inner);
            if title.is_empty() || title.len() > 64 {
                continue;
            }
            tiles.push(Tile::new(
                title.clone(),
                LinkValue::Listing(listing(&path, &title)),
            ));
        }
        while !tiles.is_empty() {
            let rest = tiles.split_off(tiles.len().min(40));
            components.push(component(
                "Browse by genre",
                HomeComponentValue::Tiles(tiles),
            ));
            tiles = rest;
        }
    }
    if components.is_empty() {
        return Err(Error::Html("HiAnime home has no supported sections".into()));
    }
    Ok(HomeLayout { components })
}

pub fn recent(episodes: Vec<Episode>) -> Vec<ShelfUpdate> {
    let mut episodes = episodes;
    episodes.sort_by(|a, b| {
        b.episode
            .partial_cmp(&a.episode)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen = HashSet::new();
    episodes
        .into_iter()
        .filter(|e| seen.insert(e.key.clone()))
        .take(4)
        .map(|e| {
            let mut update = ShelfUpdate::new().locked(e.paywalled == Some(true));
            if let Some(n) = e.episode {
                update = update.number(f64::from(n));
            }
            if let Some(title) = e.title {
                update = update.title(title);
            }
            if let Some(date) = e.date_updated {
                update = update.date(date);
            }
            update
        })
        .collect()
}

/// The spotlight already includes artwork, synopsis and chips. Only update previews need detail
/// requests: the card's sub/dub counts are counts, not evidence of individual episode numbers.
pub fn enrich<N: Transport>(net: &N, layout: &mut HomeLayout) {
    let urls: Vec<_> = layout
        .components
        .iter()
        .filter_map(|component| match &component.value {
            HomeComponentValue::Shelf(s) if s.style == ShelfStyle::Updates => Some(s),
            _ => None,
        })
        .flat_map(|s| {
            s.items
                .iter()
                .map(|i| format!("{BASE_URL}{}", i.entry.key()))
        })
        .collect();
    let requests = urls
        .iter()
        .map(|url| GetRequest {
            url,
            headers: Vec::new(),
        })
        .collect();
    let mut responses = http::get_all(net, Upstream::Site, requests).into_iter();
    for component in &mut layout.components {
        if let HomeComponentValue::Shelf(s) = &mut component.value
            && s.style == ShelfStyle::Updates
        {
            s.items = std::mem::take(&mut s.items)
                .into_iter()
                .map(|mut item| {
                    if let Some(Ok(response)) = responses.next()
                        && let Ok(episodes) =
                            parse::episodes(&String::from_utf8_lossy(&response.body))
                    {
                        for update in recent(episodes) {
                            item = item.update(update);
                        }
                    }
                    item
                })
                .collect();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn malformed_episode_and_blocked_details_leave_a_valid_home() {
        for status in [200, 403, 429] {
            let mut layout = build(include_str!("../tests/fixtures/updates.html")).expect("home");
            let HomeComponentValue::Shelf(shelf) = &layout.components[0].value else {
                panic!("updates");
            };
            let url = format!("{BASE_URL}{}", shelf.items[0].entry.key());
            let net = crate::fake::Canned::new().on(
                &url,
                status,
                r#"<section id="hk-episodes"><a class="hk-ep" href="/watch-example-episode-1-abcde"></a></section>"#,
            );
            enrich(&net, &mut layout);
            ito_rs::catalog::validate_home(&layout).expect("valid degraded home");
            let HomeComponentValue::Shelf(shelf) = &layout.components[0].value else {
                panic!("updates");
            };
            assert!(shelf.items[0].updates.is_empty());
            assert_eq!(shelf.listing.as_ref().expect("see all").id, "updates");
        }
    }

    #[test]
    fn spotlight_fallback_limits_and_tile_validation() {
        let slide = r#"<article class="hk-spot__slide"><h2 class="hk-spot__title"><a href="/details/example-abcde" title="Fallback (TV, 2026)"><span class="hk-dual" data-en="">Visible</span></a></h2><div class="hk-spot__meta"><span class="hk-tag hk-tag--sub">2020</span></div></article>"#;
        let slides = (0..21)
            .map(|index| slide.replace("example-abcde", &format!("example-{index:02}-abcde")))
            .collect::<String>();
        let html = format!(
            "{slides}<nav class=\"hk-moods\"><a class=\"hk-chip\" href=\"/genre/action\"></a><a class=\"hk-chip\" href=\"/genre/drama\">{}</a><a class=\"hk-chip\" href=\"/genre/music\">Music</a></nav>",
            "é".repeat(33),
        );
        let layout = build(&html).expect("home");
        ito_rs::catalog::validate_home(&layout).expect("valid bounded home");
        let HomeComponentValue::Featured(featured) = &layout.components[0].value else {
            panic!("featured");
        };
        assert_eq!(featured.items.len(), 20);
        assert!(
            !featured.items[0]
                .chips
                .iter()
                .any(|chip| { chip.kind == ito_rs::models::featured::ChipKind::Year })
        );
        let MediaEntry::Anime(anime) = &featured.items[0].entry else {
            panic!("anime");
        };
        assert_eq!(anime.title, "Fallback");
        let HomeComponentValue::Tiles(tiles) = &layout.components[1].value else {
            panic!("tiles");
        };
        assert_eq!(tiles.len(), 1);
    }
    #[test]
    fn updates_bound_metadata_requests_and_keep_see_all_on_failure() {
        let mut layout = build(include_str!("../tests/fixtures/updates.html")).expect("updates");
        let net = crate::fake::Canned::new();
        enrich(&net, &mut layout);
        assert_eq!(net.requests().len(), 8, "only two SDK request batches");
        let HomeComponentValue::Shelf(shelf) = &layout.components[0].value else {
            panic!("updates shelf");
        };
        assert_eq!(
            shelf.items.len(),
            8,
            "preview retains the first eight unique series"
        );
        assert_eq!(shelf.listing.as_ref().expect("see all").id, "updates");
        assert!(
            shelf.items.iter().all(|item| item.updates.is_empty()),
            "missing metadata never fabricates episodes from sub/dub counts"
        );
        ito_rs::catalog::validate_home(&layout).expect("valid fallback");
    }

    #[test]
    fn observed_details_enrich_latest_episodes_without_fabricated_dates() {
        let html = include_str!("../tests/fixtures/detail.html");
        let details = parse::details(html);
        assert_eq!(details.studios, ["Sunrise"]);
        assert!(matches!(
            details.status,
            Some(ito_rs::models::anime::Status::Completed)
        ));
        assert_eq!(details.tags, ["TV", "Comedy", "Sci-Fi"]);
        let episodes = parse::episodes(html).expect("observed episodes");
        assert_eq!(episodes.len(), 9);
        let latest = recent(episodes);
        assert_eq!(
            latest.iter().map(|u| u.number.unwrap()).collect::<Vec<_>>(),
            [9.0, 8.0, 7.0, 6.0]
        );
        assert!(latest.iter().all(|u| u.date.is_none() && !u.locked));
    }
    #[test]
    fn new_releases_target_keeps_see_all_as_its_listing_id() {
        let html = r#"<a class="hk-more" href="/new-releases">See all</a>"#;
        assert_eq!(
            target(html, "Just added").expect("listing").id,
            "new-releases"
        );
    }

    #[test]
    fn fresh_navigation_retains_the_observed_see_all_target() {
        let html = r#"<div class="hk-fresh__more"><a class="hk-btn hk-btn--soft" href="/updates">All new episodes</a></div>"#;
        assert_eq!(target(html, "New episodes").expect("listing").id, "updates");
    }

    #[test]
    fn spotlight_uses_observed_metadata_without_detail_requests() {
        let mut layout = build(include_str!("../tests/fixtures/home.html")).expect("home");
        let net = crate::fake::Canned::new();
        enrich(&net, &mut layout);
        let HomeComponentValue::Featured(f) = &layout.components[0].value else {
            panic!("featured");
        };
        assert!(
            f.items[0]
                .summary
                .as_deref()
                .expect("listing summary")
                .contains("Clover Kingdom")
        );
        assert!(f.items[0].banner.is_some());
        assert!(
            net.requests().is_empty(),
            "spotlight needs no metadata requests"
        );
        ito_rs::catalog::validate_home(&layout).expect("fallback layout");
    }
    use super::*;
    #[test]
    fn observed_spotlight_preserves_portrait_and_landscape() {
        let html = include_str!("../tests/fixtures/home.html");
        let layout = build(html).expect("observed home");
        ito_rs::catalog::validate_home(&layout).expect("valid home");
        let HomeComponentValue::Featured(f) = &layout.components[0].value else {
            panic!("featured");
        };
        assert_eq!(f.auto_advance, Some(6.5));
        let item = &f.items[0];
        assert_eq!(
            item.chips
                .iter()
                .find(|chip| chip.kind == ito_rs::models::featured::ChipKind::Year)
                .and_then(|chip| chip.number),
            Some(2026.0)
        );
        assert!(
            item.banner
                .as_deref()
                .expect("banner")
                .contains("/backdrops/")
        );
        let MediaEntry::Anime(anime) = &item.entry else {
            panic!("anime");
        };
        assert!(
            anime
                .cover
                .as_deref()
                .expect("portrait")
                .contains("/poster/")
        );
        assert_eq!(item.chips.len(), 5);
        assert_eq!(item.badge.as_ref().expect("spotlight").rank, Some(1));
        assert!(layout.components.iter().any(
            |c| matches!(&c.value, HomeComponentValue::Shelf(s) if s.items[0].rank == Some(1))
        ));
        assert!(
            layout
                .components
                .iter()
                .any(|c| matches!(&c.value, HomeComponentValue::Tiles(t) if t.len() == 2))
        );
    }
    #[test]
    fn updates_sort_dedupe_and_cap_without_inventing_dates() {
        let episodes = [2.0, 5.0, 1.0, 5.0, 4.0, 3.0]
            .into_iter()
            .map(|n| Episode {
                key: n.to_string(),
                episode: Some(n),
                title: Some(format!("Episode {n}")),
                date_updated: None,
                url: None,
                lang: None,
                paywalled: (n == 5.0).then_some(true),
            })
            .collect();
        let updates = recent(episodes);
        assert_eq!(
            updates
                .iter()
                .map(|u| u.number.unwrap())
                .collect::<Vec<_>>(),
            [5.0, 4.0, 3.0, 2.0]
        );
        assert!(updates[0].locked);
        assert!(updates.iter().all(|u| u.date.is_none()));
    }
    #[test]
    fn listing_paths_reject_navigation_and_foreign_input() {
        assert_eq!(listing_path("genre/sci-fi"), Some("genre/sci-fi"));
        for id in ["genre/../watch", "https://other.test", "genre/", "random"] {
            assert!(listing_path(id).is_none());
        }
    }
}
