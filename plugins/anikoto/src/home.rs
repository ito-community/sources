use crate::dom::{first, first_attr, first_text, selector, text};
use crate::{
    cards::{self, Card},
    series, site,
};
use ito_rs::Result;
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
    anime::{ContentRating, Episode},
    featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem},
    shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile},
};
use ito_rs::net::Request;
use scraper::Html;
use std::collections::{HashMap, HashSet};

fn listing(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 1,
    }
}
fn component(title: &str, value: HomeComponentValue) -> HomeComponent {
    HomeComponent {
        title: Some(title.into()),
        subtitle: None,
        value,
    }
}

fn spotlight(
    node: scraper::ElementRef<'_>,
    anime: ito_rs::models::anime::Anime,
    banner: Option<String>,
) -> FeaturedItem {
    let summary = first_text(node, ".ak-desc");
    let mut item = FeaturedItem::new(MediaEntry::Anime(anime));
    if let Some(banner) = banner {
        item = item.banner(banner);
    }
    if let Some(summary) = summary {
        item = item.summary(short_summary(&summary));
    }
    if let Some(label) = first_text(node, ".ak-sub") {
        item = item.badge(FeaturedBadge::new(BadgeKind::Custom).label(label));
    }
    for n in node.select(&selector(".ak-detail .it")) {
        let value = text(n);
        if first(n, ".fa-star").is_some() {
            if let Ok(rating) = value.parse() {
                item = item.chip(FeaturedChip::rating(rating, 10.0));
            }
        } else if first(n, ".fa-calendar").is_some() {
            if let Some(year) = year(&value) {
                item = item.chip(FeaturedChip::year(year));
            }
        } else if first(n, ".fa-play-circle").is_some() {
            item = item.chip(FeaturedChip::format(value));
        } else if first(n, ".fa-film").is_some()
            && let Some(n) = crate::dom::leading_number(&value)
        {
            item = item.chip(FeaturedChip::units(n as u32));
        }
    }
    item
}

/// Uses the site's spotlight teaser and same-series posters without watch-page enrichment.
fn featured_items(root: scraper::ElementRef<'_>) -> Vec<FeaturedItem> {
    let posters: HashMap<String, (Option<String>, ContentRating)> = cards::collect(root, ".item")
        .into_iter()
        .map(|c| (c.anime.key, (c.anime.cover, c.anime.content_rating)))
        .collect();
    let mut seen = HashSet::new();
    root.select(&selector("#hotest .swiper-slide"))
        .filter_map(|node| {
            let href = first_attr(node, ".ak-btns a", "href")?;
            let slug = site::slug_from_href(&href)?;
            if !seen.insert(slug.clone()) {
                return None;
            }
            let mut anime = cards::empty(slug, first_text(node, ".ak-title")?);
            if let Some((cover, rating)) = posters.get(&anime.key) {
                anime.cover = cover.clone();
                anime.content_rating = rating.clone();
            }
            let image = first_attr(node, ".cover img", "src");
            // The slider sometimes uses a portrait thumbnail when no backdrop exists.
            if anime.cover.is_none() {
                anime.cover = image
                    .as_ref()
                    .filter(|u| u.contains("/thumbnail/"))
                    .cloned();
            }
            let banner = image.filter(|u| landscape_url(u));
            Some(spotlight(node, anime, banner))
        })
        .take(20)
        .collect()
}

pub fn home() -> Result<HomeLayout> {
    let body = site::get("/home")?;
    let doc = Html::parse_document(&body);
    let root = doc.root_element();
    let recent = recent_cards(root);
    let requests: Vec<Request> = recent
        .iter()
        .filter_map(episode_id)
        .map(|id| site::ajax_request(&series::episode_path(id)))
        .collect();
    let responses = Request::send_all(&requests).into_iter().map(|r| {
        r.ok()
            .and_then(|r| site::body(r).ok())
            .and_then(|b| site::ajax_html(&b))
    });
    let featured = featured_items(root);
    let mut components = Vec::new();
    if !featured.is_empty() {
        // main.js initializes #hotest with Swiper autoplay delay: 6e3.
        components.push(component(
            "Spotlight",
            HomeComponentValue::Featured(Featured::new(featured).auto_advance(6.0)),
        ));
    }
    let items = recent_items(recent, responses);
    if !items.is_empty() {
        components.push(component(
            "Latest Episode",
            HomeComponentValue::Shelf(
                Shelf::new(ShelfStyle::Updates, items)
                    .listing(listing("latest-updated", "Latest Episode")),
            ),
        ));
    }
    let mut sets = Vec::<HashSet<String>>::new();
    for (css, title, path, style) in [
        (
            "#upcoming-anime .item",
            "Upcoming Anime",
            Some("status/not-yet-aired"),
            ShelfStyle::Posters,
        ),
        (
            ".top-table[data-name='new-release'] .item",
            "New Release",
            Some("new-release"),
            ShelfStyle::Posters,
        ),
        (
            ".top-table[data-name='new-added'] .item",
            "New Added",
            Some("status/currently-airing"),
            ShelfStyle::Posters,
        ),
        (
            ".top-table[data-name='completed'] .item",
            "Just Completed",
            Some("status/finished-airing"),
            ShelfStyle::Posters,
        ),
        (
            "#top-anime .tab-content[data-name='day'] .item",
            "Top Anime · Day",
            None,
            ShelfStyle::Ranked,
        ),
        (
            "#top-anime .tab-content[data-name='week'] .item",
            "Top Anime · Week",
            None,
            ShelfStyle::Ranked,
        ),
        (
            "#top-anime .tab-content[data-name='month'] .item",
            "Top Anime · Month",
            None,
            ShelfStyle::Ranked,
        ),
    ] {
        let cards = cards::collect(root, css);
        let keys = cards
            .iter()
            .map(|c| c.anime.key.clone())
            .collect::<HashSet<_>>();
        if keys.is_empty() || sets.contains(&keys) {
            continue;
        }
        sets.push(keys);
        if let Some(shelf) = shelf(cards, style, path.map(|p| listing(p, title))) {
            components.push(component(title, HomeComponentValue::Shelf(shelf)));
        }
    }
    for (title, css) in [
        ("Genres", "#menu a[href^='/genre/']"),
        ("Types", "#menu a[href^='/type/']"),
    ] {
        let tiles = navigation_tiles(root, css);
        for group in tiles.chunks(40) {
            components.push(component(title, HomeComponentValue::Tiles(group.to_vec())));
        }
    }
    Ok(HomeLayout { components })
}

fn navigation_tiles(root: scraper::ElementRef<'_>, css: &str) -> Vec<Tile> {
    root.select(&selector(css))
        .filter_map(|node| {
            let href = crate::dom::attr(node, "href")?;
            let title = crate::dom::attr(node, "title")?.trim();
            if title.is_empty() || title.len() > 64 {
                return None;
            }
            Some(Tile::new(
                title,
                LinkValue::Listing(listing(href.trim_start_matches('/'), title)),
            ))
        })
        .collect()
}

/// The numeric id the episode-list request needs; requests and responses must apply the same filter.
fn episode_id(card: &Card) -> Option<&str> {
    card.id
        .as_deref()
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn recent_cards(root: scraper::ElementRef<'_>) -> Vec<Card> {
    cards::collect(root, "#recent-update .item")
        .into_iter()
        .take(12)
        .collect()
}

/// `bodies` yields one episode-list body per card that has an `episode_id`, in card order.
fn recent_items(
    recent: Vec<Card>,
    mut bodies: impl Iterator<Item = Option<String>>,
) -> Vec<ShelfItem> {
    let mut items = Vec::new();
    for card in recent {
        let episodes = if episode_id(&card).is_some() {
            bodies
                .next()
                .flatten()
                .map(|h| series::episodes(&h, &card.anime.key))
                .unwrap_or_default()
        } else {
            vec![]
        };
        let updates = recent_updates(episodes);
        let mut item = ShelfItem::new(MediaEntry::Anime(card.anime));
        if updates.is_empty() {
            if let Some(number) = card.latest {
                item = item.update(ShelfUpdate::new().number(f64::from(number)));
            }
        } else {
            for update in updates {
                item = item.update(update);
            }
        }
        items.push(item);
    }
    items
}

fn landscape_url(url: &str) -> bool {
    url.contains("/background/")
        || url.contains("/anime/banner/")
        || url.starts_with("https://image.tmdb.org/t/p/original/")
        || url.starts_with("https://media.themoviedb.org/t/p/w1066_and_h600_face/")
}

fn shelf(cards: Vec<Card>, style: ShelfStyle, listing: Option<Listing>) -> Option<Shelf> {
    let items = cards
        .into_iter()
        .take(50)
        .enumerate()
        .map(|(i, card)| {
            let mut item = ShelfItem::new(MediaEntry::Anime(card.anime));
            if style == ShelfStyle::Ranked {
                item = item.rank((i + 1) as i32);
            }
            if let Some(rating) = card.rating {
                item = item.rating(rating);
            }
            if let Some(format) = card.format {
                item = item.caption(format);
            }
            item
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    let mut shelf = Shelf::new(style, items);
    if let Some(listing) = listing {
        shelf = shelf.listing(listing);
    }
    Some(shelf)
}

fn recent_updates(mut episodes: Vec<Episode>) -> Vec<ShelfUpdate> {
    episodes.sort_by(|a, b| {
        b.date_updated
            .partial_cmp(&a.date_updated)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.episode
                    .partial_cmp(&a.episode)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    episodes
        .into_iter()
        .take(4)
        .map(|e| {
            let mut update = ShelfUpdate::new();
            if let Some(number) = e.episode {
                update = update.number(f64::from(number));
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
fn short_summary(summary: &str) -> String {
    summary.chars().take(400).collect()
}
fn year(value: &str) -> Option<i32> {
    value.split(|c: char| !c.is_ascii_digit()).find_map(|s| {
        (s.len() == 4)
            .then(|| s.parse::<i32>().ok())
            .flatten()
            .filter(|y| (1800..=2200).contains(y))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_air_dates_yield_years() {
        assert_eq!(year("Nov 26, 2026"), Some(2026));
        assert_eq!(year("2026-10-04"), Some(2026));
        assert_eq!(year("Oct 20, 1999 to ?"), Some(1999));
        assert_eq!(year("?"), None);
    }
    #[test]
    fn updates_sort_by_date_then_number_and_cap_at_four() {
        let eps = (1..=6)
            .map(|n| Episode {
                key: n.to_string(),
                title: Some(format!("Episode {n}")),
                episode: Some(n as f32),
                date_updated: Some(if n == 1 { 20.0 } else { 10.0 }),
                url: None,
                lang: None,
                paywalled: None,
            })
            .collect();
        let updates = recent_updates(eps);
        assert_eq!(
            updates
                .iter()
                .map(|u| u.number.unwrap())
                .collect::<Vec<_>>(),
            [1.0, 6.0, 5.0, 4.0]
        );
        let mut item = ShelfItem::new(MediaEntry::Anime(cards::empty("one".into(), "One".into())));
        for update in updates {
            item = item.update(update);
        }
        let layout = HomeLayout {
            components: vec![component(
                "Latest",
                HomeComponentValue::Shelf(Shelf::new(ShelfStyle::Updates, vec![item])),
            )],
        };
        ito_rs::catalog::validate_home(&layout).unwrap();
        ito_rs::catalog::validate_home(
            &layout.downgraded(ito_rs::models::featured::HomeFeatures::NONE),
        )
        .unwrap();
    }
    #[test]
    fn ranked_shelves_number_in_site_order() {
        let cards = (0..60)
            .map(|n| Card {
                anime: cards::empty(format!("series-{n}"), "Title".into()),
                id: None,
                format: None,
                rating: None,
                latest: None,
            })
            .collect();
        let shelf = shelf(cards, ShelfStyle::Ranked, None).unwrap();
        assert_eq!(shelf.items.len(), 50);
        assert_eq!(shelf.items[49].rank, Some(50));
    }
    #[test]
    fn recent_responses_stay_aligned_when_a_card_has_no_valid_id() {
        let card = |key: &str, id: Option<&str>, latest: Option<f32>| Card {
            anime: cards::empty(key.into(), key.into()),
            id: id.map(Into::into),
            format: None,
            rating: None,
            latest,
        };
        let recent = vec![
            card("first", Some("101"), None),
            card("broken", Some("10x"), Some(5.0)),
            card("empty", Some(""), Some(6.0)),
            card("last", Some("103"), None),
        ];
        assert_eq!(
            recent.iter().filter_map(episode_id).collect::<Vec<_>>(),
            ["101", "103"]
        );
        let page = |n: u32| {
            Some(format!(
                r#"<a data-num="{n}" data-ids="k{n}" data-slug="{n}"><span class="d-title">Episode {n}</span></a>"#
            ))
        };
        let items = recent_items(recent, [page(7), page(9)].into_iter());
        let numbers: Vec<_> = items
            .iter()
            .map(|i| {
                i.updates
                    .iter()
                    .map(|u| u.number.unwrap())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(numbers, [vec![7.0], vec![5.0], vec![6.0], vec![9.0]]);
    }
    #[test]
    fn recent_cards_are_capped_and_navigation_skips_unusable_titles() {
        let items: String = (0..15)
            .map(|n| {
                format!(r#"<a class="item" href="/watch/s{n}"><div class="name">S{n}</div></a>"#)
            })
            .collect();
        let doc = Html::parse_document(&format!(r#"<div id="recent-update">{items}</div>"#));
        assert_eq!(recent_cards(doc.root_element()).len(), 12);
        let long = "x".repeat(65);
        let doc = Html::parse_fragment(&format!(
            r#"<div id="menu"><a href="/genre/a" title="  "></a><a href="/genre/b" title="{long}"></a><a href="/genre/c" title=" Cee "></a></div>"#
        ));
        let tiles = navigation_tiles(doc.root_element(), "#menu a[href^='/genre/']");
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].title, "Cee");
    }

    #[test]
    fn portrait_slider_fallback_is_not_a_banner() {
        assert!(!landscape_url(
            "https://cdn.anipixcdn.co/thumbnail/88ed02126f80e78850ff6954be5c50e6.jpg"
        ));
        assert!(landscape_url(
            "https://cdn.anipixcdn.co/background/b94877c900fc65a9_1791067150.webp"
        ));
        assert!(landscape_url(
            "https://s4.anilist.co/file/anilistcdn/media/anime/banner/213457-4m8VEkWwzJEq.jpg"
        ));
    }

    #[test]
    fn navigation_preserves_site_labels_and_listing_destinations() {
        let doc = Html::parse_fragment(
            r#"<div id="menu"><a href="/genre/action" title="Action"><h3>Action</h3></a><a href="/type/movie" title="Movie"><h3>Movie</h3></a></div>"#,
        );
        let tiles = navigation_tiles(doc.root_element(), "#menu a[href^='/genre/']");
        assert_eq!(tiles.len(), 1);
        let LinkValue::Listing(target) = &tiles[0].value else {
            panic!("listing expected");
        };
        assert_eq!(target.id, "genre/action");
        let home = HomeLayout {
            components: vec![component("Genres", HomeComponentValue::Tiles(tiles))],
        };
        ito_rs::catalog::validate_home(&home).unwrap();
    }
}

#[cfg(test)]
mod spotlight_tests {
    use super::*;
    #[test]
    fn observed_slide_builds_real_chips_and_falls_back_to_its_summary() {
        let doc = Html::parse_fragment(
            r#"<div class="swiper-slide"><div class="ak-sub">#1 Spotlight</div><div class="ak-detail"><span class="it"><i class="fas fa-play-circle"></i>ONA</span><span class="it"><i class="fas fa-calendar"></i>Nov 26, 2026</span><span class="it"><i class="fas fa-star"></i>7.49</span><span class="it"><i class="fas fa-film"></i>12 eps</span></div><div class="ak-desc">The earth of the distant future is covered in thick clouds.</div></div>"#,
        );
        let node = doc.select(&selector(".swiper-slide")).next().unwrap();
        let item = spotlight(
            node,
            cards::empty("fool-night-faef2".into(), "Fool Night".into()),
            None,
        );
        assert_eq!(item.chips.len(), 4);
        assert_eq!(item.chips[1].number, Some(2026.0));
        assert_eq!(item.chips[2].number, Some(7.49));
        assert_eq!(
            item.badge.as_ref().unwrap().label.as_deref(),
            Some("#1 Spotlight")
        );
        assert!(item.summary.is_some());
        let home = HomeLayout {
            components: vec![component(
                "Spotlight",
                HomeComponentValue::Featured(Featured::new(vec![item]).auto_advance(6.0)),
            )],
        };
        ito_rs::catalog::validate_home(&home).unwrap();
        ito_rs::catalog::validate_home(
            &home.downgraded(ito_rs::models::featured::HomeFeatures::NONE),
        )
        .unwrap();
    }

    #[test]
    fn listing_only_heroes_match_posters_by_key_and_keep_missing_metadata_unknown() {
        let doc = Html::parse_document(
            r#"
            <div id="hotest">
              <div class="swiper-slide"><div class="cover"><img src="https://cdn.anipixcdn.co/background/b94877c900fc65a9_1791067150.webp"></div>
                <h2 class="ak-title">Overgeared</h2><div class="ak-desc">Shin Youngwoo (a.k.a. Grid), an unlucky man in life...</div>
                <div class="ak-btns"><a href="/watch/overgeared-a487c">Watch now</a></div></div>
              <div class="swiper-slide"><div class="cover"><img src="https://cdn.anipixcdn.co/thumbnail/88ed02126f80e78850ff6954be5c50e6.jpg"></div>
                <h2 class="ak-title">Slay The Gods 2</h2><div class="ak-desc">After the crisis in Cangnan was resolved...</div>
                <div class="ak-btns"><a href="/watch/slay-the-gods-2-59e08">Watch now</a></div></div>
            </div>
            <a class="item" href="/watch/one-piece-odmau"><img src="https://cdn.anipixcdn.co/thumbnail/f899139df5e1059396431415e770c6dd.jpg"><div class="name">One Piece</div></a>
            <a class="item" href="/watch/overgeared-a487c"><img src="https://cdn.anipixcdn.co/thumbnail/d6fc82da38d7cfe2684e9db6265b295d.jpg"><div class="name">Overgeared</div></a>
        "#,
        );
        let items = featured_items(doc.root_element());
        assert_eq!(items.len(), 2);
        let MediaEntry::Anime(first) = &items[0].entry else {
            panic!("anime expected");
        };
        assert_eq!(first.key, "overgeared-a487c");
        assert_eq!(
            first.cover.as_deref(),
            Some("https://cdn.anipixcdn.co/thumbnail/d6fc82da38d7cfe2684e9db6265b295d.jpg")
        );
        assert!(matches!(first.content_rating, ContentRating::Safe));
        assert!(first.description.is_none());
        assert!(first.tags.is_none());
        assert!(first.studios.is_none());
        assert!(matches!(
            first.status,
            ito_rs::models::anime::Status::Unknown
        ));
        assert_eq!(
            items[0].summary.as_deref(),
            Some("Shin Youngwoo (a.k.a. Grid), an unlucky man in life...")
        );
        assert!(items[0].banner.is_some());
        assert!(items[0].chips.is_empty());
        let MediaEntry::Anime(second) = &items[1].entry else {
            panic!("anime expected");
        };
        assert_eq!(
            second.cover.as_deref(),
            Some("https://cdn.anipixcdn.co/thumbnail/88ed02126f80e78850ff6954be5c50e6.jpg")
        );
        assert!(items[1].banner.is_none());
        let home = HomeLayout {
            components: vec![component(
                "Spotlight",
                HomeComponentValue::Featured(Featured::new(items)),
            )],
        };
        ito_rs::catalog::validate_home(&home).unwrap();
    }
}
