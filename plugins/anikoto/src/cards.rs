use crate::dom::{attr, first, first_attr, first_text, selector, text};
use crate::site;
use ito_rs::models::anime::{Anime, ContentRating, Status};
use scraper::{ElementRef, Html};
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct Card {
    pub anime: Anime,
    pub id: Option<String>,
    pub format: Option<String>,
    pub rating: Option<f64>,
    pub latest: Option<f32>,
}

pub fn empty(slug: String, title: String) -> Anime {
    Anime {
        url: Some(site::watch_url(&slug)),
        key: slug,
        title,
        studios: None,
        description: None,
        tags: None,
        cover: None,
        status: Status::Unknown,
        content_rating: ContentRating::Safe,
        nsfw: 0,
        episodes: None,
        seasons: None,
    }
}

pub fn card(node: ElementRef<'_>) -> Option<Card> {
    let href =
        attr(node, "href").or_else(|| first(node, "a[href]").and_then(|n| attr(n, "href")))?;
    let slug = site::slug_from_href(href)?;
    let title = first_text(node, ".name").or_else(|| first_attr(node, "img", "alt"))?;
    let mut anime = empty(slug, title);
    anime.cover = first_attr(node, "img", "src");
    let tags: Vec<String> = node.select(&selector(".genre a")).map(text).collect();
    // The site's own 18+ badge (`div.adult`, styled "18+") on the poster.
    anime.content_rating = if first(node, ".adult").is_some() {
        ContentRating::Nsfw
    } else {
        content_rating("", &tags)
    };
    if !tags.is_empty() {
        anime.tags = Some(tags);
    }
    let format = first_text(node, ".poster .right")
        .or_else(|| first_text(node, ".meta .dot:not(.ep-wrap):not(.score)"));
    Some(Card {
        anime,
        id: first_attr(node, "[data-tip]", "data-tip"),
        format,
        rating: first_text(node, ".m-item.rated span, .score").and_then(|s| s.parse().ok()),
        latest: site::episode_from_href(href),
    })
}

pub fn collect(scope: ElementRef<'_>, css: &str) -> Vec<Card> {
    let mut seen = HashSet::new();
    scope
        .select(&selector(css))
        .filter_map(card)
        .filter(|c| seen.insert(c.anime.key.clone()))
        .collect()
}

pub fn page(body: &str) -> (Vec<Anime>, bool) {
    let doc = Html::parse_document(body);
    let cards = collect(doc.root_element(), "#list-items > .item");
    let next = doc
        .select(&selector(".pagination a[rel='next'][href]"))
        .next()
        .is_some();
    (cards.into_iter().map(|c| c.anime).collect(), next)
}

pub fn content_rating(label: &str, tags: &[String]) -> ContentRating {
    if label.eq_ignore_ascii_case("rx")
        || tags
            .iter()
            .any(|t| matches!(t.to_ascii_lowercase().as_str(), "hentai" | "erotica"))
    {
        ContentRating::Nsfw
    } else if label == "R+" || tags.iter().any(|t| t.eq_ignore_ascii_case("ecchi")) {
        ContentRating::Suggestive
    } else {
        ContentRating::Safe
    }
}

/// The more restrictive of two ratings.
pub fn stricter(a: ContentRating, b: ContentRating) -> ContentRating {
    if (b.clone() as i32) > (a.clone() as i32) {
        b
    } else {
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listing_cards_keep_slugs_and_decode_titles() {
        let html = r#"<div id="list-items"><div class="item"><div class="poster" data-tip="1642"><a href="https://anikototv.bz/watch/one-piece-odmau/ep-1"><img src="https://cdn.anipixcdn.co/thumbnail/f899139df5e1059396431415e770c6dd.jpg" alt="One Piece"></a></div><a class="name" href="/watch/one-piece-odmau/ep-1">One &amp; Piece</a><div class="genre"><a>Action</a></div></div></div><ul class="pagination"><a rel="next" href="?page=2">Next</a></ul>"#;
        let (entries, next) = page(html);
        assert!(next);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "one-piece-odmau");
        assert_eq!(entries[0].title, "One & Piece");
        assert!(matches!(entries[0].content_rating, ContentRating::Safe));
        assert_eq!(
            entries[0].tags.as_deref(),
            Some(["Action".into()].as_slice())
        );
        assert!(!page("<div id='list-items'></div>").1);
    }
    #[test]
    fn observed_adult_badge_marks_the_card_nsfw_without_a_hentai_genre() {
        // anikototv.bz/new-release: the poster carries <div class="adult"> (CSS renders "18+"),
        // while the genres are Action, Comedy and Sci-Fi only.
        let html = r#"<div id="list-items"><div class="item "> <div class="inner"> <div class="ani poster tip" data-tip="9739"> <a href="https://anikototv.bz/watch/super-milk-chan-6da7f/ep-1"> <div class="adult"></div> <img src="https://cdn.anipixcdn.co/thumbnail/d7517732be30e1d7c70730b4cce66544.jpg" alt="Super Milk-Chan" /> <div class="meta"> <div class="inner"> <div class="left"> <span class="ep-status sub"><span> 14</span></span> </div> <div class="right">TV</div> </div> </div> </a> </div> <div class="info"> <div class="b1"> <a class="name d-title" href="https://anikototv.bz/watch/super-milk-chan-6da7f/ep-1" data-jp="Super Milk-Chan">Super Milk-Chan</a> <div class="genre"> <a href="https://anikototv.bz/genre/action"> Action </a> , <a href="https://anikototv.bz/genre/comedy"> Comedy </a> , <a href="https://anikototv.bz/genre/sci-fi"> Sci-Fi </a> </div> </div> </div> </div></div><div class="item "> <div class="inner"> <div class="ani poster tip" data-tip="9741"> <a href="https://anikototv.bz/watch/youkai-watch-d4ce8/ep-1"> <img src="https://cdn.anipixcdn.co/thumbnail/695709587062dba4d69de6fc9a6173f6.jpg" alt="Youkai Watch!" /> </a> </div> <div class="info"> <div class="b1"> <a class="name d-title" href="https://anikototv.bz/watch/youkai-watch-d4ce8/ep-1">Youkai Watch!</a> <div class="genre"> <a href="https://anikototv.bz/genre/comedy"> Comedy </a> </div> </div> </div> </div></div>"#;
        let (entries, _) = page(html);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].key, "super-milk-chan-6da7f");
        assert_eq!(
            entries[0].tags.as_deref(),
            Some(["Action".into(), "Comedy".into(), "Sci-Fi".into()].as_slice())
        );
        assert!(matches!(entries[0].content_rating, ContentRating::Nsfw));
        assert!(matches!(entries[1].content_rating, ContentRating::Safe));
    }
    #[test]
    fn detail_rating_labels_are_case_insensitive_and_never_lower_a_card_rating() {
        assert!(matches!(content_rating("RX", &[]), ContentRating::Nsfw));
        assert!(matches!(
            content_rating("R+", &[]),
            ContentRating::Suggestive
        ));
        assert!(matches!(content_rating("PG", &[]), ContentRating::Safe));
        assert!(matches!(
            stricter(ContentRating::Nsfw, ContentRating::Suggestive),
            ContentRating::Nsfw
        ));
        assert!(matches!(
            stricter(ContentRating::Safe, ContentRating::Suggestive),
            ContentRating::Suggestive
        ));
    }
}
