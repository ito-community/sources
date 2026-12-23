//! HiAnime (hianime.ms) anime provider.
//!
//! Catalog, search, details, and episodes come from server-rendered pages. Streams come
//! from the Ryu server only: the `/stream/<token>/<lang>` hop resolves to MegaPlay's `s-2`
//! embed, and that is the sole source for both sub and dub.
//!
//! A page that lacks the structure a call needs is an error, never an empty result. A block
//! or a challenge on the watch page, the stream hop, or a stream fails the call, and nothing
//! retries around it. A blocked caption track is the one exception: it drops only that track.

use ito_rs::{
    Error, export_anime_plugin,
    models::{
        FilterItem, HomeLayout, LinkValue, Listing,
        anime::{Anime, Episode, PageResult, Video},
        featured::HomeFeatures,
    },
    net::NetResponse,
    provider::AnimeProvider,
};

#[cfg(test)]
mod fake;
mod home;
mod http;
mod markup;
mod megaplay;
mod parse;
mod player_key;
mod search;
mod settings;

use http::{Failure, GetRequest, HostNet, Transport, Upstream};
use megaplay::{CaptionCache, Lang, Stream, resolve_captions, sources_url};

pub struct HiAnimeProvider;

const BASE_URL: &str = "https://hianime.ms";
const SITE_REFERER: &str = "https://hianime.ms/";

/// Fetches a site page and returns its body as text.
fn fetch_html<N: Transport>(net: &N, url: &str) -> Result<String, Failure> {
    let response = http::get(net, Upstream::Site, url, &[])?;
    Ok(String::from_utf8_lossy(&response.body).into_owned())
}

/// Builds a listing page from its cards. A listing with no cards is always an error, since
/// every HiAnime listing has content, so a markup change never reads as an empty list.
fn listing_page(html: &str) -> ito_rs::Result<PageResult> {
    let entries = parse::cards(html);
    if entries.is_empty() {
        return Err(Error::Html(
            "HiAnime listing has no result cards".to_string(),
        ));
    }
    Ok(PageResult {
        entries,
        has_next_page: parse::has_next_page(html),
    })
}

/// Builds a search page from its cards. Zero cards is an empty page only when the page shows the
/// empty-search state (`hk-empty`), reports zero results with an "N found" heading, or shows the
/// browse count `0 titles`. Any other empty page is an error.
fn search_page(html: &str) -> ito_rs::Result<PageResult> {
    let entries = parse::cards(html);
    let empty_browse = markup::next_element(html, "span", |t| t.has_class("hk-count"))
        .is_some_and(|count| markup::text(count.inner) == "0 titles");
    let empty_state =
        parse::has_empty_state(html) || parse::result_count(html) == Some(0) || empty_browse;
    if entries.is_empty() && !empty_state {
        return Err(Error::Html(
            "HiAnime search page has no result cards".to_string(),
        ));
    }
    if entries.is_empty() {
        return Ok(PageResult {
            entries,
            has_next_page: false,
        });
    }
    Ok(PageResult {
        entries,
        has_next_page: parse::has_next_page(html),
    })
}

/// Browse returns HTTP 404 for a filtered query with no matching titles, and for a later page
/// past the last one. An unfiltered first page that returns 404 means the route moved, so it
/// is an error rather than an empty result.
fn browse_results<N: Transport>(
    net: &N,
    page: i32,
    filters: &[FilterItem],
) -> Result<PageResult, Failure> {
    let url = search::browse_url(page, filters);
    let unfiltered = url == search::browse_url(page, &[]);
    let response = http::send(net, &url, &[])?;
    let status = response.status;
    match http::check(Upstream::Site, response) {
        Err(Failure::Other(_)) if status == 404 && (!unfiltered || page > 1) => Ok(PageResult {
            entries: Vec::new(),
            has_next_page: false,
        }),
        result => {
            let response = result?;
            Ok(search_page(&String::from_utf8_lossy(&response.body))?)
        }
    }
}

/// Builds the site's current home without replacing failed pages with empty shelves.
fn home<N: Transport>(net: &N, features: HomeFeatures) -> Result<HomeLayout, Failure> {
    let html = fetch_html(net, &format!("{BASE_URL}/home"))?;
    let mut layout = home::build(&html)?;
    if features.contains(HomeFeatures::SHELVES) {
        home::enrich(net, &mut layout);
    }
    Ok(layout)
}

fn anime_list<N: Transport>(net: &N, listing: &Listing, page: i32) -> Result<PageResult, Failure> {
    let path = home::listing_path(&listing.id).ok_or(Error::Unsupported)?;
    let html = fetch_html(net, &format!("{BASE_URL}/{path}?page={page}"))?;
    Ok(listing_page(&html)?)
}

fn search_results<N: Transport>(net: &N, query: &str, page: i32) -> Result<PageResult, Failure> {
    let html = fetch_html(
        net,
        &format!(
            "{BASE_URL}/search?q={}&page={page}",
            http::encode_query(query)
        ),
    )?;
    Ok(search_page(&html)?)
}

/// Fills in the requested parts of an anime from its details page.
///
/// A details refresh overwrites only the fields the page shows. A field the page omits keeps
/// its stored value, so a page that changed shape cannot erase the library entry.
fn anime_update<N: Transport>(
    net: &N,
    mut anime: Anime,
    needs_details: bool,
    needs_episodes: bool,
) -> Result<Anime, Failure> {
    if !needs_details && !needs_episodes {
        return Ok(anime);
    }
    if !parse::is_details_path(&anime.key) {
        return Err(Error::Unsupported.into());
    }
    let html = fetch_html(net, &format!("{BASE_URL}{}", anime.key))?;

    if needs_details {
        let details = parse::details(&html);
        if let Some(title) = details.title {
            anime.title = title;
        }
        if let Some(cover) = details.cover {
            anime.cover = Some(cover);
        }
        if let Some(description) = details.description {
            anime.description = Some(description);
        }
        if let Some(status) = details.status {
            anime.status = status;
        }
        if !details.tags.is_empty() {
            anime.tags = Some(details.tags);
        }
        if !details.studios.is_empty() {
            anime.studios = Some(details.studios);
        }
        anime.url = Some(format!("{BASE_URL}{}", anime.key));
    }
    if needs_episodes {
        anime.episodes = Some(parse::episodes(&html)?);
    }
    Ok(anime)
}

/// One language's stream, from its hop page to its video.
struct Lane {
    lang: Lang,
    stage: Stage,
}

/// Where a language's stream stands between waves.
enum Stage {
    /// The hop page is a wrapper around the player: the player page is next.
    Embed { embed_url: String },
    /// The player page named the player: its getSources request is next.
    Sources {
        embed_url: String,
        sources_url: String,
        /// The player page: it names the scripts that hold the source key.
        embed_html: String,
    },
    /// getSources loaded: the caption files are next.
    Captions { stream: Stream, quality: String },
    /// Nothing more to send: the video, or the failure that ended this language.
    Done(Result<Video, Failure>),
}

/// Builds a language's first stage from its hop page. The hop page is either the player page, which
/// names the player, or a wrapper that frames it, whose frame address is fetched next. A page that
/// is neither ends the language here.
fn hop_stage(episode_id: &str, lang: Lang, hop: Result<NetResponse, Failure>) -> Stage {
    let hop = match hop {
        Ok(hop) => hop,
        Err(failure) => return Stage::Done(Err(failure)),
    };
    let embed_html = String::from_utf8_lossy(&hop.body).into_owned();
    match sources_url(&embed_html, lang) {
        Ok(sources_url) => Stage::Sources {
            embed_url: megaplay::embed_url(episode_id, lang),
            sources_url,
            embed_html,
        },
        Err(error) => match megaplay::framed_player(&embed_html) {
            Some(embed_url) => Stage::Embed { embed_url },
            None => Stage::Done(Err(error.into())),
        },
    }
}

/// Fetches the player page of every language whose hop page only framed it, together, and
/// advances each language to its getSources request.
fn embed_wave<N: Transport>(net: &N, lanes: Vec<Lane>) -> Vec<Lane> {
    let requests: Vec<GetRequest<'_>> = lanes
        .iter()
        .filter_map(|lane| match &lane.stage {
            Stage::Embed { embed_url } => Some(GetRequest {
                url: embed_url.as_str(),
                headers: vec![("Referer", SITE_REFERER)],
            }),
            _ => None,
        })
        .collect();
    let mut answers = http::get_all(net, Upstream::MegaPlay, requests).into_iter();
    lanes
        .into_iter()
        .map(|Lane { lang, stage }| {
            let stage = match stage {
                Stage::Embed { embed_url } => match answers.next() {
                    Some(Ok(page)) => {
                        let embed_html = String::from_utf8_lossy(&page.body).into_owned();
                        match sources_url(&embed_html, lang) {
                            Ok(sources_url) => Stage::Sources {
                                embed_url,
                                sources_url,
                                embed_html,
                            },
                            Err(error) => Stage::Done(Err(error.into())),
                        }
                    }
                    Some(Err(failure)) => Stage::Done(Err(failure)),
                    None => Stage::Done(Err(Failure::Other(Error::Net(
                        "MegaPlay player page answer is missing".to_string(),
                    )))),
                },
                stage => stage,
            };
            Lane { lang, stage }
        })
        .collect()
}

/// Sends getSources for every language waiting on it, together, and advances each language on its
/// answer.
fn sources_wave<N: Transport>(net: &N, lanes: Vec<Lane>) -> Vec<Lane> {
    let requests: Vec<GetRequest<'_>> = lanes
        .iter()
        .filter_map(|lane| match &lane.stage {
            Stage::Sources {
                embed_url,
                sources_url,
                ..
            } => Some(GetRequest {
                url: sources_url.as_str(),
                headers: vec![
                    ("Referer", embed_url.as_str()),
                    ("X-Requested-With", "XMLHttpRequest"),
                ],
            }),
            _ => None,
        })
        .collect();
    let mut answers = http::get_all(net, Upstream::MegaPlay, requests).into_iter();
    lanes
        .into_iter()
        .map(|Lane { lang, stage }| {
            let stage = match stage {
                Stage::Sources { embed_html, .. } => match answers.next() {
                    Some(answer) => captions_stage(net, lang, &embed_html, answer),
                    None => Stage::Done(Err(Failure::Other(Error::Net(
                        "MegaPlay getSources answer is missing".to_string(),
                    )))),
                },
                stage => stage,
            };
            Lane { lang, stage }
        })
        .collect()
}

/// Reads a getSources answer into the stream it describes.
fn captions_stage<N: Transport>(
    net: &N,
    lang: Lang,
    embed_html: &str,
    answer: Result<NetResponse, Failure>,
) -> Stage {
    let stream = answer.and_then(|sources| {
        Stream::from_sources(&sources.body, megaplay::opener(net, embed_html))
            .map_err(Failure::from)
    });
    match stream {
        Ok(stream) => Stage::Captions {
            stream,
            quality: format!("Auto {} Ryu", lang.label()),
        },
        Err(failure) => Stage::Done(Err(failure)),
    }
}

/// Inlines the caption files of every language waiting on them, in language order, and builds each
/// of those languages' video.
fn captions_wave<N: Transport>(
    net: &N,
    lanes: Vec<Lane>,
    captions: &mut CaptionCache,
) -> Vec<Lane> {
    let files: Vec<&str> = lanes
        .iter()
        .filter_map(|lane| match &lane.stage {
            Stage::Captions { stream, .. } => Some(stream.caption_files()),
            _ => None,
        })
        .flatten()
        .collect();
    let mut indices = resolve_captions(net, &files, captions).into_iter();
    lanes
        .into_iter()
        .map(|Lane { lang, stage }| {
            let stage = match stage {
                Stage::Captions { stream, quality } => {
                    Stage::Done(Ok(stream.into_video(&quality, &mut indices, captions)))
                }
                stage => stage,
            };
            Lane { lang, stage }
        })
        .collect()
}

/// Returns the call's block once the sub-then-dub walk would have reached it: the first blocked
/// language, provided no earlier language still waits on a request. Otherwise the lanes carry on.
fn settle(lanes: Vec<Lane>) -> Result<Vec<Lane>, Failure> {
    let mut waiting = false;
    let mut kept = Vec::with_capacity(lanes.len());
    for lane in lanes {
        match lane.stage {
            Stage::Done(Err(blocked @ Failure::Blocked { .. })) if !waiting => {
                return Err(blocked);
            }
            Stage::Embed { .. } | Stage::Sources { .. } | Stage::Captions { .. } => waiting = true,
            Stage::Done(_) => {}
        }
        kept.push(lane);
    }
    Ok(kept)
}

/// Resolves both languages' streams in waves: the hop pages, the player pages they frame, then getSources, then the caption
/// files. Each wave sends only what the sub-then-dub walk would still send, so a block ends the
/// call with the same error that walk gave.
fn language_videos<N: Transport>(
    net: &N,
    token: &str,
    episode_id: &str,
    captions: &mut CaptionCache,
) -> Result<Vec<Video>, Failure> {
    let hop_urls: Vec<String> = Lang::ALL
        .iter()
        .map(|lang| format!("{BASE_URL}/stream/{token}/{}", lang.as_str()))
        .collect();
    let hop_requests: Vec<GetRequest<'_>> = hop_urls
        .iter()
        .map(|url| GetRequest {
            url: url.as_str(),
            headers: vec![("Referer", SITE_REFERER)],
        })
        .collect();
    let hops = http::get_all(net, Upstream::Site, hop_requests);
    let lanes: Vec<Lane> = Lang::ALL
        .into_iter()
        .zip(hops)
        .map(|(lang, hop)| Lane {
            lang,
            stage: hop_stage(episode_id, lang, hop),
        })
        .collect();
    let lanes = settle(lanes)?;
    let lanes = settle(embed_wave(net, lanes))?;
    let lanes = settle(sources_wave(net, lanes))?;
    let lanes = settle(captions_wave(net, lanes, captions))?;

    let mut videos = Vec::new();
    for lane in lanes {
        match lane.stage {
            Stage::Done(Ok(video)) => videos.push(video),
            // One language failing does not hide the other, and the call succeeds with what
            // loaded. Only a call where neither language loads fails, in `video_list`. The log
            // line names the language and never the URL or the error.
            _ => http::note(&format!(
                "HiAnime: {} stream unavailable",
                lane.lang.label()
            )),
        }
    }
    Ok(videos)
}

fn video_list<N: Transport>(net: &N, episode: &Episode) -> Result<Vec<Video>, Failure> {
    if !parse::is_watch_path(&episode.key) {
        return Err(Error::Unsupported.into());
    }
    let html = fetch_html(net, &format!("{BASE_URL}{}", episode.key))?;
    let token = parse::watch_token(&html)?;
    let episode_id = parse::episode_id_from_token(&token)
        .ok_or_else(|| Error::Html("HiAnime stream token is malformed".to_string()))?;

    // Sub and dub share their caption tracks, so the cache lives for the whole call.
    let mut captions = CaptionCache::new();
    let videos = language_videos(net, &token, &episode_id, &mut captions)?;
    if videos.is_empty() {
        return Err(Error::Net(
            "HiAnime has no playable sub or dub stream for this episode".to_string(),
        )
        .into());
    }
    Ok(videos)
}

impl AnimeProvider for HiAnimeProvider {
    fn get_home() -> ito_rs::Result<HomeLayout> {
        Self::get_home_with(HomeFeatures::from_bits_retain(0))
    }

    fn get_home_with(features: HomeFeatures) -> ito_rs::Result<HomeLayout> {
        home(&HostNet, features).map_err(Error::from)
    }

    fn get_settings_form() -> ito_rs::Result<ito_rs::controls::SettingsForm> {
        Ok(settings::form())
    }

    fn get_anime_list(listing: Listing, page: i32) -> ito_rs::Result<PageResult> {
        anime_list(&HostNet, &listing, page).map_err(Error::from)
    }

    fn get_search_anime_list(
        query: &str,
        page: i32,
        filters: Vec<FilterItem>,
    ) -> ito_rs::Result<PageResult> {
        if !query.trim().is_empty() {
            return search_results(&HostNet, query, page).map_err(Error::from);
        }
        browse_results(&HostNet, page, &filters).map_err(Error::from)
    }

    fn get_search_capabilities() -> ito_rs::Result<ito_rs::controls::SearchCapabilities> {
        let html = fetch_html(&HostNet, &format!("{BASE_URL}/browse")).map_err(Error::from)?;
        search::capabilities(&html)
    }

    fn get_anime_update(
        anime: Anime,
        needs_details: bool,
        needs_episodes: bool,
    ) -> ito_rs::Result<Anime> {
        anime_update(&HostNet, anime, needs_details, needs_episodes).map_err(Error::from)
    }

    fn get_video_list(_anime: Anime, episode: Episode) -> ito_rs::Result<Vec<Video>> {
        let mut videos = video_list(&HostNet, &episode).map_err(Error::from)?;
        settings::arrange(&mut videos)?;
        Ok(videos)
    }

    fn handle_url(url: &str) -> ito_rs::Result<LinkValue> {
        let key = parse::anime_key_from_url(url).ok_or(Error::Unsupported)?;
        Ok(LinkValue::Anime(parse::anime(key, String::new(), None)))
    }
}

export_anime_plugin!(HiAnimeProvider);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Canned;
    use crate::http::USER_AGENT;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use ito_rs::models::anime::Status;
    use serde_json::json;

    const SHOW_KEY: &str = "/details/show-one-abcde";
    const EPISODE_KEY: &str = "/watch-show-one-episode-1-abcde";
    const CAPTION: &str = "https://megaplay.buzz/cc/en.vtt";
    const EMBED_HTML: &str = r#"<html><div id="megaplay-player" data-id="2222"></div></html>"#;
    const SOURCES_SUB: &str = "https://megaplay.buzz/stream/getSources?id=2222&type=sub";
    const SOURCES_DUB: &str = "https://megaplay.buzz/stream/getSources?id=2222&type=dub";

    fn token() -> String {
        URL_SAFE_NO_PAD.encode("2142:doe")
    }

    fn hop(lang: &str) -> String {
        format!("{BASE_URL}/stream/{}/{lang}", token())
    }

    fn episode() -> Episode {
        Episode {
            key: EPISODE_KEY.to_string(),
            title: None,
            episode: Some(1.0),
            date_updated: None,
            url: None,
            lang: None,
            paywalled: None,
        }
    }

    fn watch_page() -> String {
        format!(
            "<article class=\"hk-watch\" data-hk-watch='{{&quot;token&quot;:&quot;{}&quot;}}'></article>",
            token()
        )
    }

    fn sources(tracks: serde_json::Value) -> String {
        json!({ "sources": { "file": "https://cdn.example/master.m3u8" }, "tracks": tracks })
            .to_string()
    }

    /// A network where the episode resolves for both languages, with `tracks` as its captions.
    fn ryu_net(tracks: serde_json::Value) -> Canned {
        Canned::new()
            .on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, watch_page())
            .on(&hop("sub"), 200, EMBED_HTML)
            .on(&hop("dub"), 200, EMBED_HTML)
            .on(SOURCES_SUB, 200, sources(tracks.clone()))
            .on(SOURCES_DUB, 200, sources(tracks))
            .on(CAPTION, 200, "WEBVTT\n\n00:00.000 --> 00:01.000\nHi\n")
    }

    fn english_track() -> serde_json::Value {
        json!([{ "kind": "captions", "file": CAPTION, "label": "English" }])
    }

    #[test]
    fn video_list_returns_sub_and_dub_with_quality_labels_and_playback_headers() {
        let net = ryu_net(english_track());
        let videos = video_list(&net, &episode()).expect("videos");
        let qualities: Vec<&str> = videos.iter().map(|video| video.quality.as_str()).collect();
        assert_eq!(qualities, ["Auto SUB Ryu", "Auto DUB Ryu"]);
        for video in &videos {
            let headers = video.headers.as_ref().expect("playback headers");
            assert_eq!(
                headers.get("User-Agent").map(String::as_str),
                Some(USER_AGENT)
            );
            assert_eq!(
                headers.get("Origin").map(String::as_str),
                Some("https://megaplay.buzz")
            );
            let subtitles = video.subtitles.as_deref().expect("subtitles");
            assert_eq!(subtitles.last().map(|s| s.language.as_str()), Some("Off"));
        }
    }

    #[test]
    fn a_hop_that_only_frames_the_player_is_followed_to_the_player_page() {
        let wrapper = |lang: &str| {
            format!(
                r#"<iframe id="stage"></iframe><script>f.src="https://megaplay.buzz/stream/s-2/2142/{lang}";</script>"#
            )
        };
        let net = Canned::new()
            .on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, watch_page())
            .on(&hop("sub"), 200, wrapper("sub"))
            .on(&hop("dub"), 200, wrapper("dub"))
            .on("https://megaplay.buzz/stream/s-2/2142/sub", 200, EMBED_HTML)
            .on("https://megaplay.buzz/stream/s-2/2142/dub", 200, EMBED_HTML)
            .on(SOURCES_SUB, 200, sources(json!([])))
            .on(SOURCES_DUB, 200, sources(json!([])));
        let videos = video_list(&net, &episode()).expect("videos");
        let qualities: Vec<&str> = videos.iter().map(|video| video.quality.as_str()).collect();
        assert_eq!(qualities, ["Auto SUB Ryu", "Auto DUB Ryu"]);
        let player = net
            .requests()
            .into_iter()
            .find(|sent| sent.url == "https://megaplay.buzz/stream/s-2/2142/sub")
            .expect("player page request");
        assert_eq!(player.header("Referer"), Some(SITE_REFERER));
    }

    #[test]
    fn every_request_carries_the_one_user_agent() {
        let net = ryu_net(json!([]));
        video_list(&net, &episode()).expect("videos");
        let sent = net.requests();
        assert!(sent.len() > 3, "expected the full Ryu chain");
        for request in sent {
            assert_eq!(
                request.header("User-Agent"),
                Some(USER_AGENT),
                "request to {}",
                request.url
            );
        }
    }

    #[test]
    fn a_caption_shared_by_sub_and_dub_is_fetched_once() {
        let net = ryu_net(english_track());
        video_list(&net, &episode()).expect("videos");
        assert_eq!(net.sent_to(CAPTION), 1);
    }

    #[test]
    fn a_language_that_fails_does_not_hide_the_other() {
        let net = Canned::new()
            .on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, watch_page())
            .on(&hop("sub"), 200, EMBED_HTML)
            .on(SOURCES_SUB, 200, sources(json!([])));
        let videos = video_list(&net, &episode()).expect("sub still plays");
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].quality, "Auto SUB Ryu");
    }

    #[test]
    fn video_list_fails_when_neither_language_loads() {
        let net = Canned::new().on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, watch_page());
        let Err(failure) = video_list(&net, &episode()) else {
            panic!("expected no playable stream");
        };
        assert!(matches!(failure, Failure::Other(Error::Net(_))));
    }

    #[test]
    fn a_megaplay_block_fails_the_call_and_names_megaplay() {
        let net = Canned::new()
            .on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, watch_page())
            .on(&hop("sub"), 200, EMBED_HTML)
            .on(SOURCES_SUB, 403, "");
        let Err(failure) = video_list(&net, &episode()) else {
            panic!("expected a block");
        };
        assert!(matches!(
            failure,
            Failure::Blocked {
                upstream: Upstream::MegaPlay,
                status: 403
            }
        ));
    }

    #[test]
    fn a_blocked_dub_hop_names_the_block_once_sub_has_settled() {
        let net = Canned::new()
            .on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, watch_page())
            .on(&hop("sub"), 200, EMBED_HTML)
            .on(SOURCES_SUB, 200, sources(json!([])))
            .on(&hop("dub"), 403, "");
        let Err(failure) = video_list(&net, &episode()) else {
            panic!("expected a block");
        };
        assert!(matches!(
            failure,
            Failure::Blocked {
                upstream: Upstream::Site,
                status: 403
            }
        ));
    }

    #[test]
    fn a_sub_block_wins_over_a_dub_block_and_dub_sources_are_not_requested() {
        let net = Canned::new()
            .on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, watch_page())
            .on(&hop("sub"), 200, EMBED_HTML)
            .on(SOURCES_SUB, 403, "")
            .on(&hop("dub"), 403, "");
        let Err(failure) = video_list(&net, &episode()) else {
            panic!("expected a block");
        };
        assert!(matches!(
            failure,
            Failure::Blocked {
                upstream: Upstream::MegaPlay,
                status: 403
            }
        ));
        assert_eq!(net.sent_to(SOURCES_DUB), 0);
    }

    #[test]
    fn a_challenge_page_on_a_success_status_blocks_the_watch_page() {
        let net = Canned::new().on(
            &format!("{BASE_URL}{EPISODE_KEY}"),
            200,
            "<html>window._cf_chl_opt = {};</html>",
        );
        let Err(failure) = video_list(&net, &episode()) else {
            panic!("expected a block");
        };
        assert!(matches!(
            failure,
            Failure::Blocked {
                upstream: Upstream::Site,
                status: 200
            }
        ));
    }

    #[test]
    fn browse_zero_count_is_an_empty_page_not_missing_markup() {
        // Synthetic zero-count regression using the observed browse count element.
        let page = search_page(r#"<span class="hk-count">0 titles</span>"#).expect("empty browse");
        assert!(page.entries.is_empty());
        assert!(!page.has_next_page);
        assert!(search_page(r#"<span class="hk-count">1 titles</span>"#).is_err());
    }

    #[test]
    fn browse_404_is_empty_only_when_filtered_or_past_the_first_page() {
        let url = search::browse_url(2, &[]);
        // Synthetic response: a browse page past the last one returns page-not-found.
        let net = Canned::new().on(&url, 404, "<html><title>Page not found</title></html>");
        let page = browse_results(&net, 2, &[]).expect("empty later browse");
        assert!(page.entries.is_empty());
        assert!(!page.has_next_page);

        // An unfiltered first page that is not found means the route moved, so it is an error.
        let first = search::browse_url(1, &[]);
        let net = Canned::new().on(&first, 404, "<html><title>Page not found</title></html>");
        assert!(browse_results(&net, 1, &[]).is_err());

        // A filtered first page with no matches is an empty page.
        let filters = [FilterItem {
            type_name: "select".into(),
            name: "type".into(),
            value: ito_rs::models::FilterValue::String("OVA".into()),
        }];
        let filtered = search::browse_url(1, &filters);
        let net = Canned::new().on(&filtered, 404, "<html><title>Page not found</title></html>");
        let page = browse_results(&net, 1, &filters).expect("empty filtered browse");
        assert!(page.entries.is_empty());
        let net = Canned::new().on(
            &filtered,
            404,
            "<html><title>Just a moment...</title></html>",
        );
        assert!(browse_results(&net, 1, &filters).is_err());

        for status in [403, 429, 500] {
            let net = Canned::new().on(&url, status, "");
            assert!(browse_results(&net, 2, &[]).is_err());
        }
        assert!(browse_results(&Canned::new(), 2, &[]).is_err());
    }

    #[test]
    fn home_only_enriches_for_shelf_hosts() {
        for (features, requests) in [
            (HomeFeatures::from_bits_retain(0), 1),
            (HomeFeatures::SHELVES, 9),
        ] {
            let net = Canned::new().on(
                &format!("{BASE_URL}/home"),
                200,
                include_str!("../tests/fixtures/updates.html"),
            );
            let layout = home(&net, features).expect("home");
            ito_rs::catalog::validate_home(&layout).expect("valid home");
            assert_eq!(net.requests().len(), requests);
        }
    }

    #[test]
    fn home_rejects_empty_markup() {
        let net = Canned::new().on(&format!("{BASE_URL}/home"), 200, "<main></main>");
        assert!(matches!(
            home(&net, HomeFeatures::from_bits_retain(0)),
            Err(Failure::Other(Error::Html(_)))
        ));
    }

    #[test]
    fn home_preserves_block_errors() {
        let net = Canned::new().on(&format!("{BASE_URL}/home"), 403, "");
        assert!(matches!(
            home(&net, HomeFeatures::from_bits_retain(0)),
            Err(Failure::Blocked { status: 403, .. })
        ));
    }

    #[test]
    fn listing_page_without_cards_is_an_error_not_an_empty_list() {
        let net = Canned::new().on(
            &format!("{BASE_URL}/most-popular?page=2"),
            200,
            "<main></main>",
        );
        let listing = Listing {
            id: "most-popular".to_string(),
            name: "Most Popular".to_string(),
            kind: 0,
        };
        let Err(failure) = anime_list(&net, &listing, 2) else {
            panic!("expected an error");
        };
        assert!(matches!(failure, Failure::Other(Error::Html(_))));
    }

    #[test]
    fn a_search_page_with_the_empty_state_is_an_empty_page() {
        let net = Canned::new().on(
            &format!("{BASE_URL}/search?q=zzzz&page=1"),
            200,
            r#"<main><div class="hk-empty"><h1>Nothing found for "zzzz"</h1></div></main>"#,
        );
        let page = search_results(&net, "zzzz", 1).expect("empty page");
        assert!(page.entries.is_empty());
        assert!(!page.has_next_page);
    }

    #[test]
    fn search_that_reports_zero_results_is_an_empty_page() {
        let net = Canned::new().on(
            &format!("{BASE_URL}/search?q=nothing&page=1"),
            200,
            "<h1><span>0</span> found</h1>",
        );
        let page = search_results(&net, "nothing", 1).expect("empty page");
        assert!(page.entries.is_empty());
        assert!(!page.has_next_page);
    }

    #[test]
    fn search_that_reports_results_but_shows_no_cards_is_an_error() {
        let net = Canned::new().on(
            &format!("{BASE_URL}/search?q=one+piece&page=1"),
            200,
            "<h1><span>58</span> found</h1>",
        );
        let Err(failure) = search_results(&net, "one piece", 1) else {
            panic!("expected an error");
        };
        assert!(matches!(failure, Failure::Other(Error::Html(_))));
    }

    #[test]
    fn details_refresh_keeps_the_fields_the_page_omits() {
        let net = Canned::new().on(
            &format!("{BASE_URL}{SHOW_KEY}"),
            200,
            "<main><h1>Changed layout</h1><section id=\"hk-episodes\"></section></main>",
        );
        let mut anime = parse::anime(SHOW_KEY.to_string(), "Show One".to_string(), None);
        anime.description = Some("Stored synopsis".to_string());
        anime.status = Status::Ongoing;
        let anime = anime_update(&net, anime, true, false).expect("update");
        assert_eq!(anime.description.as_deref(), Some("Stored synopsis"));
        assert!(matches!(anime.status, Status::Ongoing));
        assert_eq!(anime.title, "Show One");
    }

    #[test]
    fn episodes_update_fails_when_the_episode_section_is_missing() {
        let net = Canned::new().on(
            &format!("{BASE_URL}{SHOW_KEY}"),
            200,
            "<main><h1>Changed layout</h1></main>",
        );
        let anime = parse::anime(SHOW_KEY.to_string(), "Show One".to_string(), None);
        let Err(failure) = anime_update(&net, anime, false, true) else {
            panic!("expected an error");
        };
        assert!(matches!(failure, Failure::Other(Error::Html(_))));
    }

    #[test]
    fn a_stream_token_that_is_not_base64url_fails_the_call() {
        let html = "<article class=\"hk-watch\" data-hk-watch='{&quot;token&quot;:&quot;bad%token&quot;}'></article>";
        let net = Canned::new().on(&format!("{BASE_URL}{EPISODE_KEY}"), 200, html);
        let Err(failure) = video_list(&net, &episode()) else {
            panic!("expected an error");
        };
        assert!(matches!(failure, Failure::Other(Error::Html(_))));
    }

    #[test]
    fn a_movie_anime_update_with_needs_episodes_returns_one_episode() {
        let key = "/details/your-name-7k2m9";
        let movie_watch = "/watch-your-name-7k2m9";
        let net = Canned::new().on(
            &format!("{BASE_URL}{key}"),
            200,
            format!(r#"<main><div class="hk-title__kick"><span class="hk-tag--line">Movie</span></div><a href="{movie_watch}">Watch</a></main>"#),
        );
        let anime = parse::anime(key.to_string(), "Your Name".to_string(), None);
        let anime = anime_update(&net, anime, false, true).expect("update");
        let episodes = anime.episodes.expect("episodes");
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].key, movie_watch);
        assert_eq!(episodes[0].episode, Some(1.0));
    }

    #[test]
    fn an_upcoming_show_updates_with_an_empty_episode_list() {
        let net = Canned::new().on(
            &format!("{BASE_URL}{SHOW_KEY}"),
            200,
            r#"<main><dl class="hk-facts"><dt>Status</dt><dd>Not aired yet</dd></dl></main>"#,
        );
        let anime = parse::anime(SHOW_KEY.to_string(), "Show One".to_string(), None);
        let anime = anime_update(&net, anime, true, true).expect("update");
        assert_eq!(anime.episodes.map(|episodes| episodes.len()), Some(0));
        assert!(matches!(anime.status, Status::Unknown));
    }

    /// Synthetic trimmed details markup: the canned update/parser path is tested, not captured site data.
    const EPISODE_LIST_PAGE: &str = r#"<main>
<section id="hk-episodes" class="hk-eps">
  <div class="hk-eps__range" data-range="1-3"><button data-hk-range="1">1-3</button></div>
  <a class="hk-ep" href="/watch-show-one-episode-1-abcde" data-ep="1" data-name="Pilot"><span class="hk-ep__num">1</span></a>
  <a class="hk-ep" href="/watch-show-one-episode-2-abcde" data-ep="2" data-name="Second"><span class="hk-ep__num">2</span></a>
  <a class="hk-ep" href="/watch-show-one-episode-3-abcde" data-ep="3" data-name="Third"><span class="hk-ep__num">3</span></a>
</section>
</main>"#;

    #[test]
    fn episode_keys_are_pinned_for_the_episode_list_fixture() {
        let net = Canned::new().on(&format!("{BASE_URL}{SHOW_KEY}"), 200, EPISODE_LIST_PAGE);
        let anime = parse::anime(SHOW_KEY.to_string(), "Show One".to_string(), None);
        let anime = anime_update(&net, anime, false, true).expect("update");
        let keys: Vec<String> = anime
            .episodes
            .expect("episodes")
            .into_iter()
            .map(|episode| episode.key)
            .collect();
        assert_eq!(
            keys,
            [
                "/watch-show-one-episode-1-abcde",
                "/watch-show-one-episode-2-abcde",
                "/watch-show-one-episode-3-abcde",
            ]
        );
    }
}
