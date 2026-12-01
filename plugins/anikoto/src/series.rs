use crate::dom::{attr, first_attr, first_text, selector, text};
use crate::{cards, site};
use ito_rs::models::anime::{Anime, Episode, Season, Status};
use ito_rs::net::Request;
use ito_rs::{Error, Result};
use scraper::Html;
use std::collections::HashSet;

pub fn details(anime: &mut Anime, body: &str) -> Option<String> {
    let doc = Html::parse_document(body);
    let root = doc.root_element();
    if let Some(title) = first_text(root, "h1.title") {
        anime.title = title;
    }
    if let Some(cover) = first_attr(root, ".binfo .poster img", "src") {
        anime.cover = Some(cover);
    }
    if let Some(description) = first_text(root, ".synopsis .content") {
        anime.description = Some(description);
    }
    let tags: Vec<String> = root
        .select(&selector(".bmeta a[href*='/genre/']"))
        .map(text)
        .collect();
    let rating = first_text(root, ".binfo i.rating").unwrap_or_default();
    // The detail page's label can be milder than the card's 18+ badge, so never lower a rating.
    anime.content_rating = cards::stricter(
        anime.content_rating.clone(),
        cards::content_rating(&rating, &tags),
    );
    if !tags.is_empty() {
        anime.tags = Some(tags);
    }
    let studios: Vec<String> = root
        .select(&selector(".bmeta a[href*='/studio/']"))
        .map(text)
        .collect();
    if !studios.is_empty() {
        anime.studios = Some(studios);
    }
    if let Some(status) = first_attr(root, ".bmeta a[href*='/status/']", "href") {
        anime.status = if status.ends_with("/finished-airing") {
            Status::Completed
        } else if status.ends_with("/currently-airing") {
            Status::Ongoing
        } else {
            Status::Unknown
        };
    }
    first_attr(root, "#watch-main", "data-id")
}

pub fn episode_path(id: &str) -> String {
    format!(
        "/ajax/episode/list/{id}?vrf={}",
        site::encode(&site::vrf(id))
    )
}

pub fn episodes(body: &str, slug: &str) -> Vec<Episode> {
    let doc = Html::parse_fragment(body);
    let mut seen = HashSet::new();
    doc.select(&selector("a[data-num][data-ids]"))
        .filter_map(|node| {
            let number = attr(node, "data-num")?.parse::<f32>().ok()?;
            if !number.is_finite() {
                return None;
            }
            let key = attr(node, "data-ids")?.to_owned();
            if key.is_empty() || !seen.insert(key.clone()) {
                return None;
            }
            let title = first_text(node, ".d-title");
            let timestamp = attr(node, "data-timestamp")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.0 && *v <= 1e11);
            let number_slug =
                attr(node, "data-slug").unwrap_or_else(|| attr(node, "data-num").unwrap_or(""));
            Some(Episode {
                key,
                title,
                episode: Some(number),
                date_updated: timestamp,
                url: Some(format!("{}/ep-{number_slug}", site::watch_url(slug))),
                lang: None,
                paywalled: None,
            })
        })
        .collect()
}

pub fn seasons(body: &str) -> Vec<Season> {
    let doc = Html::parse_fragment(body);
    doc.select(&selector(".season"))
        .filter_map(|node| {
            let href = first_attr(node, "a[href]", "href")?;
            Some(Season {
                key: site::slug_from_href(&href)?,
                title: first_text(node, ".name")?,
                is_current: node.value().classes().any(|c| c == "active"),
            })
        })
        .collect()
}

pub fn update(mut anime: Anime, needs_details: bool, needs_episodes: bool) -> Result<Anime> {
    let body = site::get(&format!("/watch/{}", anime.key))?;
    let mut parsed = anime.clone();
    let id = details(&mut parsed, &body)
        .ok_or_else(|| Error::Server("Anikoto returned an unexpected series page".into()))?;
    if needs_details {
        anime = parsed;
        anime.url = Some(site::watch_url(&anime.key));
    }
    let mut requests = Vec::new();
    if needs_episodes {
        requests.push(site::ajax_request(&episode_path(&id)));
    }
    if needs_details {
        requests.push(site::ajax_request(&format!("/api/seasons/{id}")));
    }
    let mut responses = Request::send_all(&requests).into_iter();
    if needs_episodes {
        let body = site::body(responses.next().ok_or(Error::Unsupported)??)?;
        let html = site::ajax_html(&body)
            .ok_or_else(|| Error::Server("Anikoto could not load episodes".into()))?;
        anime.episodes = Some(episodes(&html, &anime.key));
    }
    if needs_details
        && let Some(Ok(response)) = responses.next()
        && let Ok(body) = site::body(response)
        && let Some(html) = site::ajax_html(&body)
    {
        let parsed = seasons(&html);
        if !parsed.is_empty() {
            anime.seasons = Some(parsed);
        }
    }
    Ok(anime)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observed_episode_attributes_preserve_dates_titles_and_playback_key() {
        let html = r##"<a href="#" data-num="1" data-slug="1" data-ids="MnBnWEhKWlNLUEtZ" data-timestamp="1795706430"><span class="d-title">Episode 1</span></a><a data-num="2" data-slug="2" data-ids="second" data-timestamp="1795713608"><span class="d-title">Enter the Great Swordsman!</span></a>"##;
        let rows = episodes(html, "fool-night-faef2");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "MnBnWEhKWlNLUEtZ");
        assert_eq!(rows[0].date_updated, Some(1795706430.0));
        assert_eq!(rows[1].episode, Some(2.0));
        assert_eq!(rows[1].title.as_deref(), Some("Enter the Great Swordsman!"));
        assert_eq!(
            rows[0].url.as_deref(),
            Some("https://anikototv.bz/watch/fool-night-faef2/ep-1")
        );
        assert_eq!(episodes(&(html.to_owned() + html), "a").len(), 2);
    }
    #[test]
    fn details_distinguish_finished_from_currently_airing() {
        let html = r#"<div id="watch-main" data-id="9038"><h1 class="title">Fool Night</h1><div class="bmeta"><a href="/status/finished-airing">Finished Airing</a><a href="/studio/sunrise">Sunrise</a><a href="/genre/drama">Drama</a></div><div class="synopsis"><div class="content">A world &amp; plants.</div></div></div>"#;
        let mut anime = cards::empty("fool-night-faef2".into(), "".into());
        assert_eq!(details(&mut anime, html).as_deref(), Some("9038"));
        assert!(matches!(anime.status, Status::Completed));
        assert_eq!(anime.description.as_deref(), Some("A world & plants."));
        assert_eq!(anime.studios.unwrap(), ["Sunrise"]);
    }
    #[test]
    fn details_keep_the_card_s_adult_rating_when_the_page_label_is_milder() {
        // Observed: titles carrying the card's 18+ badge show "R+" on their detail page.
        let html = r#"<div id="watch-main" data-id="9739"><div class="binfo"><i class="rating">R+</i></div><div class="bmeta"><a href="/genre/comedy">Comedy</a></div></div>"#;
        let mut anime = cards::empty("super-milk-chan-6da7f".into(), "".into());
        anime.content_rating = ito_rs::models::anime::ContentRating::Nsfw;
        details(&mut anime, html);
        assert!(matches!(
            anime.content_rating,
            ito_rs::models::anime::ContentRating::Nsfw
        ));
        let mut fresh = cards::empty("x".into(), "".into());
        details(&mut fresh, html);
        assert!(matches!(
            fresh.content_rating,
            ito_rs::models::anime::ContentRating::Suggestive
        ));
    }
    #[test]
    fn seasons_keep_current_and_slug() {
        let parsed = seasons(
            r#"<div class="season active"><a href="/watch/slime-season-4-0u851"><div class="name">Season 4</div></a></div>"#,
        );
        assert_eq!(parsed[0].key, "slime-season-4-0u851");
        assert!(parsed[0].is_current);
    }
}
