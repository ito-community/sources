//! The site's trending slider, latest chapter feed and genre navigation.
use std::collections::HashSet;

use ito_rs::{
    Error, Result,
    models::{
        HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
        featured::{BadgeKind, Featured, FeaturedBadge, FeaturedChip, FeaturedItem},
        shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile},
    },
    net::Request,
};
use scraper::{ElementRef, Html};

use crate::{ImageUse, dates, image, manga, selector, series_path, text};

fn card(node: ElementRef<'_>) -> Result<Option<MediaEntry>> {
    let Some(anchor) = node
        .select(&selector(".post-title a[href], .widget-title a[href]")?)
        .next()
    else {
        return Ok(None);
    };
    let Some(path) = anchor.value().attr("href").and_then(series_path) else {
        return Ok(None);
    };
    let title = text(anchor);
    if title.is_empty() {
        return Ok(None);
    }
    Ok(Some(MediaEntry::Manga(manga(
        &path,
        title,
        node.select(&selector("img")?)
            .find_map(|img| image(img, ImageUse::Cover)),
    ))))
}

fn spotlights(root: &Html) -> Result<Vec<FeaturedItem>> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for node in root
        .select(&selector(".popular-slider .slider__item")?)
        .take(20)
    {
        let Some(entry) = card(node)? else {
            continue;
        };
        if !seen.insert(entry.key().to_owned()) {
            continue;
        }
        // TRENDING is the widget's own heading; Hot is separately stated on each card.
        let mut item = FeaturedItem::new(entry);
        if node
            .select(&selector(".manga-title-badges.hot")?)
            .next()
            .is_some()
        {
            item = item.badge(FeaturedBadge::new(BadgeKind::Custom).label("Hot"));
        }
        items.push(item);
    }
    Ok(items)
}

/// Display form of a site label: first letter capitalised, the rest lower-case.
fn display_case(value: &str) -> String {
    let lower = value.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn enrich(item: &mut FeaturedItem, html: &str) -> Result<()> {
    let MediaEntry::Manga(m) = &item.entry else {
        return Ok(());
    };
    // The page head also styles `listing-chapters_wrap`; cut at the body element, not the CSS.
    let bounded_html = html
        .split_once("<div class=\"listing-chapters_wrap")
        .map_or(html, |(before, _)| before);
    let root = Html::parse_document(bounded_html);
    let updated = crate::parse_update_root(m.clone(), &root, true, false, None)?;
    let mut chips = Vec::new();
    let mut page_type = None;
    for row in root.select(&selector(".post-content_item")?) {
        let heading = row
            .select(&selector(".summary-heading")?)
            .map(text)
            .collect::<String>();
        let value = row
            .select(&selector(".summary-content")?)
            .map(text)
            .collect::<String>();
        if heading.trim() == "Release" {
            if let Ok(year) = value.trim().parse() {
                chips.push(FeaturedChip::year(year));
            }
        } else if heading.trim() == "Type" {
            let label = display_case(value.trim());
            if !label.is_empty() {
                page_type = Some(label.clone());
                chips.push(FeaturedChip::format(label));
            }
        }
    }
    let summary = updated.description.clone();
    if let Some(tags) = &updated.tags {
        chips.extend(
            tags.iter()
                .filter(|tag| {
                    page_type
                        .as_deref()
                        .is_none_or(|page_type| !tag.eq_ignore_ascii_case(page_type))
                })
                .take(3)
                .cloned()
                .map(FeaturedChip::genre),
        );
    }
    let mut enriched = FeaturedItem::new(MediaEntry::Manga(updated));
    if let Some(summary) = summary {
        enriched = enriched.summary(summary);
    }
    enriched.badge = item.badge.take();
    for chip in chips {
        enriched = enriched.chip(chip);
    }
    if let (MediaEntry::Manga(original), MediaEntry::Manga(updated)) =
        (&item.entry, &mut enriched.entry)
    {
        updated.cover = updated.cover.take().or_else(|| original.cover.clone());
    }
    *item = enriched;
    Ok(())
}

/// Newest first: by date, then by chapter number.
fn newest_first(a: &ShelfUpdate, b: &ShelfUpdate) -> std::cmp::Ordering {
    b.date
        .partial_cmp(&a.date)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| {
            b.number
                .partial_cmp(&a.number)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

fn updates(root: &Html, now: Option<f64>) -> Result<Vec<ShelfItem>> {
    let mut items: Vec<ShelfItem> = Vec::new();
    for node in root.select(&selector("#loop-content .page-item-detail")?) {
        let Some(entry) = card(node)? else {
            continue;
        };
        let index = items
            .iter()
            .position(|item| item.entry.key() == entry.key());
        let mut item = index
            .map(|i| items.remove(i))
            .unwrap_or_else(|| ShelfItem::new(entry));
        let mut candidates: Vec<ShelfUpdate> = Vec::new();
        for row in node.select(&selector(".list-chapter .chapter-item")?) {
            let Some(anchor) = row.select(&selector(".chapter a[href]")?).next() else {
                continue;
            };
            let label = text(anchor);
            let path = anchor.value().attr("href").unwrap_or_default();
            let mut update = ShelfUpdate::new().title(label.clone());
            if let Some(number) = crate::chapter_number(&label, path) {
                update = update.number(number);
            }
            if let Some(date) = row
                .select(&selector(".post-on")?)
                .next()
                .and_then(|date| dates::parse(&text(date), now))
            {
                update = update.date(date);
            }
            if !item
                .updates
                .iter()
                .chain(&candidates)
                .any(|old| old.number == update.number && old.title == update.title)
            {
                candidates.push(update);
            }
        }
        // Keep this card's newest four; the item-level sort below keeps the newest overall.
        candidates.sort_by(newest_first);
        for update in candidates.into_iter().take(4) {
            item = item.update(update);
        }
        item.updates.sort_by(newest_first);
        item.updates.truncate(4);
        if let Some(index) = index {
            items.insert(index, item);
        } else {
            items.push(item);
        }
    }
    items.truncate(50);
    Ok(items)
}

fn genres(root: &Html) -> Result<Vec<Tile>> {
    let mut seen = HashSet::new();
    let mut tiles = Vec::new();
    for anchor in root.select(&selector(".menu-item-object-wp-manga-genre > a[href]")?) {
        let Some(path) = anchor.value().attr("href").and_then(crate::site_path) else {
            continue;
        };
        let Some(genre) = path
            .strip_prefix("/manga-genre/")
            .map(|s| s.trim_matches('/'))
            .filter(|s| crate::slug(s))
        else {
            continue;
        };
        if !seen.insert(genre.to_owned()) {
            continue;
        }
        let title = text(anchor).trim().to_owned();
        if title.is_empty() || title.len() > 64 {
            continue;
        }
        tiles.push(Tile::new(
            title.clone(),
            LinkValue::Listing(Listing {
                id: format!("genre:{genre}"),
                name: title,
                kind: 0,
            }),
        ));
    }
    Ok(tiles)
}

fn layout(root: &Html, now: Option<f64>, featured: Vec<FeaturedItem>) -> Result<HomeLayout> {
    let mut components = Vec::new();
    if !featured.is_empty() {
        let mut carousel = Featured::new(featured);
        // template.js enables autoplay from this attribute; Slick's shipped default is 3000ms.
        if root
            .select(&selector(".popular-slider[data-autoplay='1']")?)
            .next()
            .is_some()
        {
            carousel = carousel.auto_advance(3.0);
        }
        components.push(HomeComponent {
            title: Some("Trending".into()),
            subtitle: None,
            value: HomeComponentValue::Featured(carousel),
        });
    }
    let latest = updates(root, now)?;
    if !latest.is_empty() {
        components.push(HomeComponent {
            title: Some("Latest updates".into()),
            subtitle: None,
            value: HomeComponentValue::Shelf(
                Shelf::new(ShelfStyle::Updates, latest).listing(crate::browse_listing()),
            ),
        });
    }
    // The sidebar's Manga Hot repeats the same trending series, so do not duplicate it.
    let tiles = genres(root)?;
    for group in tiles.chunks(40) {
        components.push(HomeComponent {
            title: Some("Genres".into()),
            subtitle: None,
            value: HomeComponentValue::Tiles(group.to_vec()),
        });
    }
    if components.is_empty() {
        return Err(Error::Html("ManhuaPlus home manga were not found".into()));
    }
    Ok(HomeLayout { components })
}

pub(super) fn get() -> Result<HomeLayout> {
    let (html, now) = crate::request_dated("/")?;
    let root = Html::parse_document(&html);
    let mut items = spotlights(&root)?;
    let requests: Vec<_> = items
        .iter()
        .take(4)
        .map(|item| crate::page_request(&format!("/manga/{}/", item.entry.key())))
        .collect();
    for (item, response) in items.iter_mut().take(4).zip(Request::send_all(&requests)) {
        if let Ok(response) = response
            && let Ok((html, _)) = crate::response_document(response)
        {
            // Listing art and title remain useful when an individual detail page fails.
            let _ = enrich(item, &html);
        }
    }
    layout(&root, now, items)
}

pub(super) fn listing_path(id: &str, page: i32) -> Result<String> {
    if let Some(genre) = id.strip_prefix("genre:").filter(|s| crate::slug(s)) {
        if page < 1 {
            return Err(Error::Unsupported);
        }
        return Ok(if page == 1 {
            format!("/manga-genre/{genre}/")
        } else {
            format!("/manga-genre/{genre}/page/{page}/")
        });
    }
    if id == "manga" || id == "/manga/" {
        return crate::listing_path(page, None);
    }
    Err(Error::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_home_is_valid_and_enrichment_keeps_cover_identity() {
        let root = Html::parse_document(include_str!("../tests/fixtures/home.html"));
        let mut featured = spotlights(&root).unwrap();
        assert_eq!(featured[0].entry.key(), "martial-peak");
        enrich(
            &mut featured[0],
            include_str!("../tests/fixtures/detail.html"),
        )
        .unwrap();
        assert!(
            matches!(&featured[0].entry, MediaEntry::Manga(m) if m.cover.as_deref().is_some_and(|cover| cover.contains("thumbbbbb-193x278.jpg")))
        );
        assert!(featured[0].summary.is_some());
        assert!(featured[0].banner.is_none());
        assert!(
            featured[0]
                .chips
                .iter()
                .any(|chip| chip.number == Some(2018.0))
        );
        assert!(
            featured[0]
                .chips
                .iter()
                .any(|chip| chip.text.as_deref() == Some("Manhua"))
        );
        let home = layout(&root, Some(1796030400.0), featured).unwrap();
        ito_rs::catalog::validate_home(&home).unwrap();
        let HomeComponentValue::Featured(featured) = &home.components[0].value else {
            panic!("featured first");
        };
        assert_eq!(featured.auto_advance, Some(3.0));
        let HomeComponentValue::Shelf(shelf) = &home.components[1].value else {
            panic!("updates second");
        };
        assert_eq!(shelf.style, ShelfStyle::Updates);
        assert_eq!(shelf.items[0].updates[0].number, Some(540.1));
        assert!(shelf.items[0].updates[0].date > shelf.items[0].updates[1].date);
        assert!(shelf.listing.is_some());
        assert_eq!(
            listing_path("genre:action", 2).unwrap(),
            "/manga-genre/action/page/2/"
        );
        assert!(listing_path("genre:../evil", 1).is_err());
    }
    #[test]
    fn invalid_empty_updates_are_skipped_and_home_remains_valid() {
        let root = Html::parse_document(
            "<div id='loop-content'><div class='page-item-detail'><div class='post-title'><a href='/manga/example/'>Example</a></div><div class='list-chapter'><div class='chapter-item'><span class='chapter'><a href='/manga/example/chapter-special/'></a></span></div></div></div></div>",
        );
        let result = layout(&root, None, Vec::new()).unwrap();
        ito_rs::catalog::validate_home(&result).unwrap();
        let HomeComponentValue::Shelf(shelf) = &result.components[0].value else {
            panic!("updates shelf expected");
        };
        assert!(shelf.items[0].updates.is_empty());
    }
}
