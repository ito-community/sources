//! The LuaComics home page: a featured carousel of the site's hand-made banners with each series'
//! real details, the curated and trending shelves, trending listing tiles, and the latest updates.

use std::collections::HashSet;

use ito_rs::Result;
use ito_rs::catalog::{MAX_FEATURED_ITEMS, MAX_SHELF_ITEMS, MAX_SHELF_UPDATES};
use ito_rs::html::Node;
use ito_rs::models::featured::{Featured, FeaturedChip, FeaturedItem};
use ito_rs::models::manga::{ContentRating, Manga, Status, Viewer};
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
};
use ito_rs::net::Request;

use crate::models::{ApiHomeChapter, ApiSeries, ApiSeriesDetail, SeriesResponse};
use crate::time::parse_iso;
use crate::{API_URL, BASE_URL, LuaComic, api_request};

const RECOMMENDED_TITLE: &str = "Recommended";
const EDITORS_CHOICE_TITLE: &str = "Editor's Choice";
const EDITORS_CHOICE_LISTING: &str = "EditorsChoice";
const TRENDING_TODAY_TITLE: &str = "Trending Today";
const TRENDING_TODAY_LISTING: &str = "TrendingDaily";
const TRENDING_TITLE: &str = "Trending";
const TRENDING_WEEKLY_LISTING: &str = "TrendingWeekly";
const TRENDING_ALL_LISTING: &str = "TrendingAll";
const LATEST_TITLE: &str = "Latest Updates";
const LATEST_LISTING: &str = "Latest";

/// Builds the LuaComics home layout. Sections are independent: a response that failed or did not
/// parse drops only its own section.
pub fn home() -> Result<HomeLayout> {
    // The three requests are independent, so they go out together.
    let mut responses = Request::send_all(&[
        Request::get(BASE_URL),
        api_request(format!("{API_URL}/trending?type=daily")),
        api_request(format!(
            "{API_URL}/query?page=1&perPage=20&series_type=Comic&orderBy=latest&adult=true&status=All&tags_ids=[]"
        )),
    ])
    .into_iter();
    let front = responses.next();
    let daily = responses.next();
    let latest = responses.next();

    let page = front
        .and_then(Result::ok)
        .map(|response| Node::new(&response.body));
    let slides = page.as_ref().map(carousel_slides).unwrap_or_default();
    let details = series_details(&slides);

    let mut components = Vec::new();
    components.extend(featured(&slides, &details));
    if let Some(page) = &page {
        components.extend(recommended(page));
        components.extend(editors_choice(page));
    }
    let daily_series = daily
        .and_then(Result::ok)
        .and_then(|response| serde_json::from_slice::<Vec<ApiSeries>>(&response.body).ok());
    components.extend(daily_series.and_then(trending_today));
    components.push(trending_tiles());
    let latest_page = latest
        .and_then(Result::ok)
        .and_then(|response| serde_json::from_slice::<SeriesResponse>(&response.body).ok());
    components.extend(latest_page.and_then(|page| latest_updates(page.data)));

    Ok(HomeLayout { components })
}

/// One carousel slide: the series it opens and its hand-made banner.
struct Slide {
    slug: String,
    banner: Option<String>,
}

/// The hero carousel's slides in site order, one per series.
fn carousel_slides(page: &Node) -> Vec<Slide> {
    let Some(carousel) = first(page, "div[role='region'][aria-roledescription='carousel']") else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    carousel
        .select("a[href^='/series/']")
        .map(|links| {
            links
                .iter()
                .filter_map(|link| {
                    let slug = series_slug(&link.attr("href").ok().flatten()?)?.to_owned();
                    seen.insert(slug.clone()).then(|| Slide {
                        banner: first_attr(link, "img", "src").and_then(|src| image_url(&src)),
                        slug,
                    })
                })
                .take(MAX_FEATURED_ITEMS)
                .collect()
        })
        .unwrap_or_default()
}

/// The slides only name their series by slug, so each series' title, cover and synopsis come from
/// the API. The lookups go out together; one that fails leaves only that slide without details.
fn series_details(slides: &[Slide]) -> Vec<Option<ApiSeriesDetail>> {
    if slides.is_empty() {
        return Vec::new();
    }
    let requests: Vec<Request> = slides
        .iter()
        .map(|slide| api_request(format!("{API_URL}/series/{}", slide.slug)))
        .collect();
    Request::send_all(&requests)
        .into_iter()
        .map(|response| {
            response
                .ok()
                .and_then(|response| serde_json::from_slice(&response.body).ok())
        })
        .collect()
}

/// The carousel as a featured component. Readers page through it themselves: the site does not
/// auto-advance its banners.
fn featured(slides: &[Slide], details: &[Option<ApiSeriesDetail>]) -> Option<HomeComponent> {
    let items: Vec<FeaturedItem> = slides
        .iter()
        .enumerate()
        .map(|(index, slide)| featured_item(slide, details.get(index).and_then(Option::as_ref)))
        .collect();
    (!items.is_empty()).then(|| HomeComponent {
        title: None,
        subtitle: None,
        value: HomeComponentValue::Featured(Featured::new(items)),
    })
}

/// A slide with its series' details. Without details the title falls back to the slug, and the
/// cover, synopsis and chips stay absent.
fn featured_item(slide: &Slide, detail: Option<&ApiSeriesDetail>) -> FeaturedItem {
    let text = |value: Option<&String>| {
        value
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let title = text(detail.and_then(|detail| detail.title.as_ref()))
        .unwrap_or_else(|| LuaComic::slug_to_title(&slide.slug));
    let cover = detail
        .and_then(|detail| detail.thumbnail.as_deref())
        .and_then(image_url);
    let summary = text(detail.and_then(|detail| detail.description.as_ref()));
    let mut manga = series_manga(&slide.slug, title, cover);
    manga.description = summary.clone();
    if let Some(status) = detail.and_then(|detail| detail.status.as_deref()) {
        manga.status = LuaComic::status(status);
    }
    let mut item = FeaturedItem::new(MediaEntry::Manga(manga));
    if let Some(banner) = &slide.banner {
        item = item.banner(banner.as_str());
    }
    if let Some(summary) = summary {
        item = item.summary(summary);
    }
    if let Some(rating) = detail.and_then(|detail| detail.rating) {
        // The site rates out of 10.
        item = item.chip(FeaturedChip::rating(rating, 10.0));
    }
    if let Some(year) = detail
        .and_then(|detail| detail.release_year)
        .filter(|year| year.fract() == 0.0 && (1900.0..=2200.0).contains(year))
    {
        item = item.chip(FeaturedChip::year(year as i32));
    }
    item
}

fn recommended(page: &Node) -> Option<HomeComponent> {
    let section = first(page, "div.embla")?;
    let cards = dedupe(cards_in(&section, "div.embla__slide"));
    poster_shelf(RECOMMENDED_TITLE, None, cards)
}

/// The site's curated section, found by its heading. Other containers are ignored.
fn editors_choice(page: &Node) -> Option<HomeComponent> {
    let section = page
        .select("div.container")
        .ok()?
        .into_iter()
        .find(|section| {
            first_text(section, "h1").is_some_and(|heading| {
                let heading = heading.to_lowercase();
                heading.contains("editor") && heading.contains("choice")
            })
        })?;
    let cards = dedupe(cards_in(&section, "div.grid > div"));
    poster_shelf(
        EDITORS_CHOICE_TITLE,
        Some(listing(EDITORS_CHOICE_LISTING, EDITORS_CHOICE_TITLE)),
        cards,
    )
}

fn trending_today(series: Vec<ApiSeries>) -> Option<HomeComponent> {
    let entries = dedupe(
        series
            .into_iter()
            .map(LuaComic::api_series_to_manga)
            .collect(),
    );
    let items = entries
        .into_iter()
        .enumerate()
        .filter_map(|(index, manga)| {
            let rank = i32::try_from(index + 1).ok()?;
            Some(ShelfItem::new(MediaEntry::Manga(manga)).rank(rank))
        })
        .collect();
    shelf(
        TRENDING_TODAY_TITLE,
        ShelfStyle::Ranked,
        Some(listing(TRENDING_TODAY_LISTING, TRENDING_TODAY_TITLE)),
        items,
    )
}

/// The weekly and all-time rankings, as tiles that open their listings.
fn trending_tiles() -> HomeComponent {
    HomeComponent {
        title: Some(TRENDING_TITLE.to_owned()),
        subtitle: None,
        value: HomeComponentValue::Tiles(vec![
            Tile::new(
                "This Week",
                LinkValue::Listing(listing(TRENDING_WEEKLY_LISTING, "This Week")),
            ),
            Tile::new(
                "All Time",
                LinkValue::Listing(listing(TRENDING_ALL_LISTING, "All Time")),
            ),
        ]),
    }
}

/// Each series shows its newest chapters, newest first. Chapters still behind the site's paywall are
/// listed too and marked locked, as the series' own chapter list marks them.
fn latest_updates(series: Vec<ApiSeries>) -> Option<HomeComponent> {
    let mut seen = HashSet::new();
    let items = series
        .into_iter()
        .filter(|series| seen.insert(series.series_slug.clone()))
        .take(MAX_SHELF_ITEMS)
        .map(|mut series| {
            let updates = newest_chapters(
                series.paid_chapters.take().unwrap_or_default(),
                series.free_chapters.take().unwrap_or_default(),
            );
            let manga = LuaComic::api_series_to_manga(series);
            updates
                .into_iter()
                .fold(ShelfItem::new(MediaEntry::Manga(manga)), ShelfItem::update)
        })
        .collect();
    shelf(
        LATEST_TITLE,
        ShelfStyle::Updates,
        Some(listing(LATEST_LISTING, LATEST_TITLE)),
        items,
    )
}

/// The newest paid and free chapters merged by release date, newest first. Undated chapters sort
/// last, keeping their feed order.
fn newest_chapters(paid: Vec<ApiHomeChapter>, free: Vec<ApiHomeChapter>) -> Vec<ShelfUpdate> {
    let mut chapters: Vec<(ApiHomeChapter, bool, Option<f64>)> = paid
        .into_iter()
        .map(|chapter| (chapter, true))
        .chain(free.into_iter().map(|chapter| (chapter, false)))
        .map(|(chapter, locked)| {
            let date = chapter.created_at.as_deref().and_then(parse_iso);
            (chapter, locked, date)
        })
        .collect();
    chapters.sort_by(|a, b| match (a.2, b.2) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    chapters
        .into_iter()
        .take(MAX_SHELF_UPDATES)
        .map(|(chapter, locked, date)| {
            let mut update = ShelfUpdate::new().locked(locked);
            if let Some(number) = chapter.index {
                update = update.number(number);
            }
            if let Some(title) = chapter.chapter_name {
                update = update.title(title);
            }
            if let Some(date) = date {
                update = update.date(date);
            }
            update
        })
        .collect()
}

fn poster_shelf(
    title: &str,
    listing: Option<Listing>,
    entries: Vec<Manga>,
) -> Option<HomeComponent> {
    let items = entries
        .into_iter()
        .map(|manga| ShelfItem::new(MediaEntry::Manga(manga)))
        .collect();
    shelf(title, ShelfStyle::Posters, listing, items)
}

fn shelf(
    title: &str,
    style: ShelfStyle,
    listing: Option<Listing>,
    items: Vec<ShelfItem>,
) -> Option<HomeComponent> {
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

fn listing(id: &str, name: &str) -> Listing {
    Listing {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: 0,
    }
}

/// Keeps the first entry per series key, and at most one shelf's worth of entries.
fn dedupe(entries: Vec<Manga>) -> Vec<Manga> {
    let mut seen = HashSet::new();
    entries
        .into_iter()
        .filter(|manga| seen.insert(manga.key.clone()))
        .take(MAX_SHELF_ITEMS)
        .collect()
}

fn cards_in(section: &Node, selector: &str) -> Vec<Manga> {
    section
        .select(selector)
        .map(|slides| slides.iter().filter_map(card).collect())
        .unwrap_or_default()
}

/// A series card from a site section. The title comes from its heading, falling back to the slug.
fn card(slide: &Node) -> Option<Manga> {
    let slug = series_slug(&first_attr(slide, "a", "href")?)?.to_owned();
    let title = first_text(slide, "h5").unwrap_or_else(|| LuaComic::slug_to_title(&slug));
    let cover = first_attr(slide, "img", "src").and_then(|src| image_url(&src));
    Some(series_manga(&slug, title, cover))
}

fn series_manga(slug: &str, title: String, cover: Option<String>) -> Manga {
    Manga {
        key: format!("/series/{slug}"),
        title,
        cover,
        url: Some(format!("{BASE_URL}/series/{slug}")),
        status: Status::Unknown,
        description: None,
        tags: None,
        authors: None,
        artist: None,
        content_rating: ContentRating::Safe,
        nsfw: 0,
        viewer: Viewer::Default,
        chapters: None,
        catalog: None,
    }
}

/// The slug of a `/series/<slug>` link, relative or on the site. Deeper paths are not series.
fn series_slug(href: &str) -> Option<&str> {
    let path = href.strip_prefix(BASE_URL).unwrap_or(href);
    let slug = path.strip_prefix("/series/")?.split(['?', '#']).next()?;
    (!slug.is_empty() && !slug.contains('/')).then_some(slug)
}

/// The image as an absolute http(s) URL. Site image proxy links (`/_next/image?url=<encoded>&w=…`)
/// resolve to the encoded media URL.
fn image_url(src: &str) -> Option<String> {
    let proxied = src
        .split_once('?')
        .and_then(|(_, query)| query.split('&').find_map(|pair| pair.strip_prefix("url=")));
    let url = match proxied {
        Some(encoded) => percent_decode(encoded)?,
        None if src.starts_with("http://") || src.starts_with("https://") => src.to_owned(),
        None if src.starts_with('/') => format!("{BASE_URL}{src}"),
        None => return None,
    };
    (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
}

/// Decodes `%XX` escapes as UTF-8. A malformed escape or non-UTF-8 result yields None.
fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let high = hex_digit(rest.next()?)?;
            let low = hex_digit(rest.next()?)?;
            bytes.push((high << 4) | low);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

fn first(node: &Node, selector: &str) -> Option<Node> {
    node.select(selector).ok()?.into_iter().next()
}

fn first_attr(node: &Node, selector: &str, name: &str) -> Option<String> {
    first(node, selector)?.attr(name).ok().flatten()
}

/// The trimmed text of the first match, or None when it is absent or blank.
fn first_text(node: &Node, selector: &str) -> Option<String> {
    let text = first(node, selector)?.text().ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::catalog::validate_home;
    use ito_rs::models::featured::HomeFeatures;
    use ito_rs::models::manga::Status;

    fn series_row(slug: &str) -> ApiSeries {
        serde_json::from_value(serde_json::json!({
            "id": 1,
            "title": format!("Title {slug}"),
            "series_slug": slug,
            "thumbnail": "https://media.luacomic.org/cover.png",
            "status": "Ongoing"
        }))
        .expect("a series row parses")
    }

    /// A latest-feed row as the API sends it: string indexes, newer chapters behind the paywall.
    fn latest_row() -> ApiSeries {
        serde_json::from_str(
            r#"{"id":777,"title":"Fresh","series_slug":"fresh","thumbnail":"https://media.luacomic.org/f.webp","status":"Ongoing",
            "paid_chapters":[{"id":84092,"chapter_name":"Chapter 26","chapter_slug":"chapter-26","created_at":"2026-11-30T16:13:38.377Z","freed_at":null}],
            "free_chapters":[
              {"id":63182,"chapter_name":"Chapter 25","chapter_slug":"chapter-25","created_at":"2026-11-23T17:00:21.163Z","index":"25.0"},
              {"id":51621,"chapter_name":"Chapter 24","chapter_slug":"chapter-24","created_at":"2026-11-16T15:56:37.419Z","index":"24.0"},
              {"id":50911,"chapter_name":"Chapter 23","chapter_slug":"chapter-23","created_at":"2026-11-09T15:00:00.000Z","index":"23.0"},
              {"id":50000,"chapter_name":"Chapter 22","chapter_slug":"chapter-22","created_at":"2026-11-02T15:00:00.000Z","index":"22.0"}
            ]}"#,
        )
        .expect("a real latest-feed row parses")
    }

    fn slide(slug: &str, banner: Option<&str>) -> Slide {
        Slide {
            slug: slug.to_owned(),
            banner: banner.map(str::to_owned),
        }
    }

    fn detail() -> ApiSeriesDetail {
        serde_json::from_str(
            r#"{"id":77,"title":"I Need to Raise My Sister Properly","series_slug":"i-need-to-raise-my-sister-properly",
            "thumbnail":"https://media.luacomic.org/file/V4IKlhs/oysh4jdz78cza3mqd08i6pih.webp",
            "description":"Transported into a novel as the villain's half-sister.","tags":[],"rating":9.29,
            "status":"Ongoing","release_year":"2023"}"#,
        )
        .expect("a real series detail parses")
    }

    #[test]
    fn banner_links_decode_to_the_media_url() {
        assert_eq!(
            image_url(
                "/_next/image?url=https%3A%2F%2Fmedia.luacomic.org%2Fbanners%2Fone.png&w=3840&q=90"
            )
            .as_deref(),
            Some("https://media.luacomic.org/banners/one.png")
        );
        assert_eq!(image_url("data:image/png;base64,AAAA"), None);
        assert_eq!(
            image_url("/_next/image?url=https%3A%2F%2Fmedia.luacomic.org%2Fbad%zz.png"),
            None
        );
    }

    #[test]
    fn featured_items_carry_the_series_details_and_fall_back_to_the_slug() {
        let slides = [
            slide(
                "i-need-to-raise-my-sister-properly",
                Some("https://media.luacomic.org/file/V4IKlhs/k7f7unhq3cp2sg1foefrybpp.png"),
            ),
            slide("two-words", None),
        ];
        let component = featured(&slides, &[Some(detail()), None]).expect("slides make a carousel");
        let HomeComponentValue::Featured(featured) = component.value else {
            panic!("expected a featured component");
        };
        assert_eq!(featured.auto_advance, None);
        let first = &featured.items[0];
        let MediaEntry::Manga(manga) = &first.entry else {
            panic!("expected a manga entry");
        };
        assert_eq!(manga.title, "I Need to Raise My Sister Properly");
        assert_eq!(
            manga.cover.as_deref(),
            Some("https://media.luacomic.org/file/V4IKlhs/oysh4jdz78cza3mqd08i6pih.webp")
        );
        assert!(matches!(manga.status, Status::Ongoing));
        assert_eq!(
            first.banner.as_deref(),
            Some("https://media.luacomic.org/file/V4IKlhs/k7f7unhq3cp2sg1foefrybpp.png")
        );
        assert_eq!(
            first.summary.as_deref(),
            Some("Transported into a novel as the villain's half-sister.")
        );
        let chips: Vec<Option<f64>> = first.chips.iter().map(|chip| chip.number).collect();
        assert_eq!(chips, [Some(9.29), Some(2023.0)]);

        let second = &featured.items[1];
        let MediaEntry::Manga(manga) = &second.entry else {
            panic!("expected a manga entry");
        };
        assert_eq!(manga.title, "Two Words");
        assert_eq!(manga.cover, None);
        assert_eq!(second.banner, None);
        assert_eq!(second.summary, None);
        assert!(second.chips.is_empty());
    }

    #[test]
    fn trending_today_ranks_after_dedupe_and_caps_at_the_shelf_limit() {
        let series = vec![series_row("a"), series_row("a"), series_row("b")];
        let component = trending_today(series).expect("the ranking produces a shelf");
        let HomeComponentValue::Shelf(shelf) = component.value else {
            panic!("expected a shelf");
        };
        assert!(matches!(shelf.style, ShelfStyle::Ranked));
        assert_eq!(shelf.items.len(), 2);
        assert_eq!(shelf.items[0].rank, Some(1));
        assert_eq!(shelf.items[1].rank, Some(2));

        let many = (0..MAX_SHELF_ITEMS + 10)
            .map(|n| series_row(&format!("series-{n}")))
            .collect();
        let component = trending_today(many).expect("the ranking produces a shelf");
        let HomeComponentValue::Shelf(shelf) = component.value else {
            panic!("expected a shelf");
        };
        assert_eq!(shelf.items.len(), MAX_SHELF_ITEMS);
        assert_eq!(
            shelf.items.last().and_then(|item| item.rank),
            Some(MAX_SHELF_ITEMS as i32)
        );
    }

    #[test]
    fn latest_updates_merge_paid_and_free_chapters_newest_first() {
        let component =
            latest_updates(vec![latest_row()]).expect("the latest feed produces a shelf");
        let HomeComponentValue::Shelf(shelf) = component.value else {
            panic!("expected a shelf");
        };
        assert!(matches!(shelf.style, ShelfStyle::Updates));
        let updates = &shelf.items[0].updates;
        let titles: Vec<&str> = updates.iter().filter_map(|u| u.title.as_deref()).collect();
        assert_eq!(
            titles,
            ["Chapter 26", "Chapter 25", "Chapter 24", "Chapter 23"]
        );
        let locked: Vec<bool> = updates.iter().map(|u| u.locked).collect();
        assert_eq!(locked, [true, false, false, false]);
        assert_eq!(updates[0].number, None);
        assert_eq!(updates[1].number, Some(25.0));
        // 2026-11-23T17:00:21.163Z
        assert_eq!(updates[1].date, Some(1_795_453_221.163));
    }

    #[test]
    fn trending_tiles_open_the_weekly_and_all_time_listings() {
        let HomeComponentValue::Tiles(tiles) = trending_tiles().value else {
            panic!("expected tiles");
        };
        let ids: Vec<&str> = tiles
            .iter()
            .map(|tile| match &tile.value {
                LinkValue::Listing(listing) => listing.id.as_str(),
                _ => panic!("tiles link to listings"),
            })
            .collect();
        assert_eq!(ids, ["TrendingWeekly", "TrendingAll"]);
    }

    #[test]
    fn the_home_layout_validates_and_lowers_for_hosts_without_shelves() {
        let slides = [slide(
            "i-need-to-raise-my-sister-properly",
            Some("https://media.luacomic.org/file/V4IKlhs/k7f7unhq3cp2sg1foefrybpp.png"),
        )];
        let home = HomeLayout {
            components: vec![
                featured(&slides, &[Some(detail())]).expect("slides make a carousel"),
                trending_tiles(),
                trending_today(vec![series_row("a")]).expect("the ranking produces a shelf"),
                latest_updates(vec![latest_row()]).expect("the latest feed produces a shelf"),
            ],
        };
        validate_home(&home).expect("the home layout validates");

        let lowered = home.downgraded(HomeFeatures::NONE);
        validate_home(&lowered).expect("the layout lowered for a host without shelves validates");
        assert!(lowered.components.iter().all(|component| !matches!(
            component.value,
            HomeComponentValue::Shelf(_) | HomeComponentValue::Tiles(_)
        )));
    }
}
