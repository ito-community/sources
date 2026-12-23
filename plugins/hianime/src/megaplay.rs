//! MegaPlay sources for HiAnime's Ryu server, `s-2` route only.
//!
//! The caller fetches HiAnime's `/stream/<token>/<lang>` hop, which the host resolves to either
//! the MegaPlay page or a wrapper page that frames it. This module finds the player page, reads
//! the player id, asks getSources, decrypts `enc` when present, and builds the playable video
//! with its caption tracks.
//! Intro and outro data are not parsed: Ito's model has no field for them.

use crate::http::{self, GetRequest, Transport, USER_AGENT, Upstream};
use crate::markup;
use crate::player_key::{self, Live, Page};
use base64::{Engine, engine::general_purpose::STANDARD};
use ito_rs::{
    Error,
    models::anime::{Subtitle, Video},
};
use std::collections::HashMap;

const ORIGIN: &str = "https://megaplay.buzz";
const ORIGIN_REFERER: &str = "https://megaplay.buzz/";

/// Largest caption file that is inlined. A larger track is dropped, not inlined.
const CAPTION_LIMIT: usize = 512 * 1024;

/// Most caption tracks one provider call inlines, across sub and dub. Later tracks are dropped.
const CAPTION_TRACK_BUDGET: usize = 12;

/// Most source caption bytes one provider call inlines, across sub and dub.
const CAPTION_BYTE_BUDGET: usize = 2 * 1024 * 1024;

/// Caption tracks resolved during one provider call. Sub and dub share their tracks, so each file
/// is fetched once, and the budgets cap what one call inlines across both languages.
#[derive(Default)]
pub struct CaptionCache {
    /// Track URL to its index in `inlined`. `None` marks a track that was not inlined.
    tracks: HashMap<String, Option<usize>>,
    /// Inlined WebVTT data URLs. Each is stored once and shared by index.
    inlined: Vec<String>,
    /// Source WebVTT bytes inlined so far.
    inlined_bytes: usize,
}

impl CaptionCache {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Audio language of a Ryu stream.
#[derive(Debug, Clone, Copy)]
pub enum Lang {
    Sub,
    Dub,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::Sub, Lang::Dub];

    /// The language segment HiAnime and MegaPlay use in their paths.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sub => "sub",
            Self::Dub => "dub",
        }
    }

    /// The label shown in the quality name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Sub => "SUB",
            Self::Dub => "DUB",
        }
    }
}

/// Returns the MegaPlay embed URL for an episode on the `s-2` route.
pub fn embed_url(episode_id: &str, lang: Lang) -> String {
    format!("{ORIGIN}/stream/s-2/{episode_id}/{}", lang.as_str())
}

/// Returns the MegaPlay player address a wrapper page frames, or `None` for any other page.
///
/// The wrapper sets the frame's address in its own script. The address is read from the page text,
/// and only a MegaPlay `/stream/` address on the expected origin is accepted.
pub fn framed_player(wrapper_html: &str) -> Option<String> {
    let prefix = format!("{ORIGIN}/stream/");
    let start = wrapper_html.find(&prefix)?;
    let address: String = wrapper_html[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '/' | '.' | '-' | '_'))
        .collect();
    (address.len() > prefix.len()).then_some(address)
}

/// Returns the getSources URL for the player on an embed page.
pub fn sources_url(embed_html: &str, lang: Lang) -> Result<String, Error> {
    let player_id = find_player_id(embed_html)
        .ok_or_else(|| Error::Html("MegaPlay player id not found".to_string()))?;
    Ok(format!(
        "{ORIGIN}/stream/getSources?id={player_id}&type={}",
        lang.as_str()
    ))
}

/// A stream read from its getSources response, before its caption files are fetched.
pub struct Stream {
    file: String,
    /// The caption tracks, in the order the response lists them.
    tracks: Vec<Track>,
}

/// A caption track: the file to inline and the label it is shown with.
struct Track {
    file: String,
    label: String,
}

impl Stream {
    /// Reads a getSources response. A response that is not JSON, or names no stream file, is an
    /// error. `open` turns an encrypted `enc` into the stream file.
    pub fn from_sources(
        body: &[u8],
        open: impl FnOnce(&str) -> Result<String, Error>,
    ) -> Result<Self, Error> {
        let json: serde_json::Value = serde_json::from_slice(body)
            .map_err(|_| Error::Html("MegaPlay sources are not JSON".to_string()))?;
        let file = file_url(&json, open)?;
        Ok(Self {
            file,
            tracks: caption_tracks(&json),
        })
    }

    /// The caption files, in track order.
    pub fn caption_files(&self) -> impl Iterator<Item = &str> {
        self.tracks.iter().map(|track| track.file.as_str())
    }

    /// Builds the stream's video. `indices` holds each caption track's index in the cache, in
    /// track order, as [`resolve_captions`] returns them.
    pub fn into_video(
        self,
        quality: &str,
        indices: &mut impl Iterator<Item = Option<usize>>,
        captions: &CaptionCache,
    ) -> Video {
        let mut subtitles = Vec::new();
        for (track, index) in self.tracks.iter().zip(indices) {
            if let Some(index) = index {
                subtitles.push(Subtitle {
                    url: captions.inlined[index].clone(),
                    language: track.label.clone(),
                    format: "vtt".to_string(),
                    is_hardsub: false,
                });
            }
        }
        subtitles.push(Subtitle {
            url: vtt_data_url(b"WEBVTT\n\n"),
            language: "Off".to_string(),
            format: "vtt".to_string(),
            is_hardsub: false,
        });

        let headers = HashMap::from([
            ("Referer".to_string(), ORIGIN_REFERER.to_string()),
            ("Origin".to_string(), ORIGIN.to_string()),
            ("User-Agent".to_string(), USER_AGENT.to_string()),
        ]);
        Video {
            url: self.file,
            quality: quality.to_string(),
            headers: Some(headers),
            audio_tracks: None,
            subtitles: Some(subtitles),
        }
    }
}

/// The caption tracks of a getSources response, in order. Only `captions` tracks are inlined.
fn caption_tracks(json: &serde_json::Value) -> Vec<Track> {
    json.get("tracks")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|track| track.get("kind").and_then(serde_json::Value::as_str) == Some("captions"))
        .filter_map(|track| {
            Some(Track {
                file: track.get("file")?.as_str()?.to_string(),
                label: track
                    .get("label")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Unknown")
                    .to_string(),
            })
        })
        .collect()
}

/// Reads the numeric player id from the element with `id="megaplay-player"`.
///
/// Falls back to an element that carries both `data-id` and `data-realid`.
fn find_player_id(html: &str) -> Option<String> {
    let anchored = markup::tags(html)
        .find(|tag| tag.attr("id").as_deref() == Some("megaplay-player"))
        .and_then(|tag| tag.attr("data-id"));
    let fallback = markup::tags(html)
        .find(|tag| tag.attr("data-realid").is_some())
        .and_then(|tag| tag.attr("data-id"));
    numeric(anchored).or_else(|| numeric(fallback))
}

fn numeric(id: Option<String>) -> Option<String> {
    id.filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Returns the stream URL from `sources` (object or array) or from the encrypted `enc`, which
/// `open` decrypts.
fn file_url(
    json: &serde_json::Value,
    open: impl FnOnce(&str) -> Result<String, Error>,
) -> Result<String, Error> {
    let plain = match json.get("sources") {
        Some(serde_json::Value::Array(sources)) => sources
            .first()
            .and_then(|source| source.get("file"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        Some(serde_json::Value::Object(source)) => source
            .get("file")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        _ => {
            if let Some(enc) = json.get("enc").and_then(serde_json::Value::as_str) {
                return open(enc);
            }
            None
        }
    };
    plain.ok_or_else(|| Error::Html("MegaPlay sources have no file".to_string()))
}

/// Returns the decryptor for one player page: the known key first, then the player's current
/// scripts when the key has changed. `embed_html` is the player page that names those scripts.
pub fn opener<'a, N: Transport>(
    net: &'a N,
    embed_html: &'a str,
) -> impl FnOnce(&str) -> Result<String, Error> + 'a {
    move |enc| {
        let host = Live::new(crate::BASE_URL, |urls: &[String]| fetch_scripts(net, urls));
        let page = Page {
            origin: ORIGIN,
            html: embed_html,
        };
        player_key::decrypt(&host, &page, enc).map_err(|error| Error::Host(error.to_string()))
    }
}

/// Downloads the player's scripts together. A script that is blocked or fails is `None`.
fn fetch_scripts<N: Transport>(net: &N, urls: &[String]) -> Vec<Option<Vec<u8>>> {
    let requests: Vec<GetRequest<'_>> = urls
        .iter()
        .map(|url| GetRequest {
            url,
            headers: vec![("Referer", ORIGIN_REFERER)],
        })
        .collect();
    http::get_all(net, Upstream::MegaPlay, requests)
        .into_iter()
        .map(|answer| answer.ok().map(|response| response.body))
        .collect()
}

/// Inlines the caption files in `files`, in order, and returns each one's index in
/// `captions.inlined`, or `None` when that track is not inlined.
///
/// The result is the same as resolving the files one at a time: a file is fetched only when that
/// walk would fetch it, and the files one round needs go out together.
pub fn resolve_captions<N: Transport>(
    net: &N,
    files: &[&str],
    captions: &mut CaptionCache,
) -> Vec<Option<usize>> {
    let mut fetched: HashMap<String, Option<Vec<u8>>> = HashMap::new();
    let mut indices = Vec::with_capacity(files.len());
    for (position, &file) in files.iter().enumerate() {
        if let Some(known) = captions.tracks.get(file) {
            indices.push(*known);
            continue;
        }
        if captions.inlined.len() >= CAPTION_TRACK_BUDGET {
            http::note("MegaPlay: caption track skipped, track budget reached");
            indices.push(None);
            continue;
        }
        if !fetched.contains_key(file) {
            // The walk fetches an unknown file while the track budget has room. Each of the next
            // `room` unknown files is reached under budget whatever the earlier ones inline, so
            // the walk fetches all of them too.
            let room = CAPTION_TRACK_BUDGET - captions.inlined.len();
            let mut round: Vec<&str> = Vec::new();
            for &ahead in &files[position..] {
                if round.len() == room {
                    break;
                }
                if !captions.tracks.contains_key(ahead)
                    && !fetched.contains_key(ahead)
                    && !round.contains(&ahead)
                {
                    round.push(ahead);
                }
            }
            let requests: Vec<GetRequest<'_>> = round
                .iter()
                .map(|&url| GetRequest {
                    url,
                    headers: vec![("Origin", ORIGIN), ("Referer", ORIGIN_REFERER)],
                })
                .collect();
            let answers = http::get_all(net, Upstream::MegaPlay, requests);
            for (url, answer) in round.into_iter().zip(answers) {
                // A blocked or failed caption has no body, and only that track is dropped.
                fetched.insert(url.to_string(), answer.ok().map(|response| response.body));
            }
        }
        let body = fetched.remove(file).flatten();
        indices.push(settle_caption(captions, file, body));
    }
    indices
}

/// Records a caption file's fetched body (`None` when the fetch failed) in the cache, and returns
/// its index when it is inlined.
///
/// `None` means the track is not inlined: its body is not WebVTT, is over [`CAPTION_LIMIT`], or
/// would pass [`CAPTION_BYTE_BUDGET`]. Only that track is dropped.
fn settle_caption(captions: &mut CaptionCache, file: &str, body: Option<Vec<u8>>) -> Option<usize> {
    let inlined = body.and_then(|body| {
        let fits = captions.inlined_bytes + body.len() <= CAPTION_BYTE_BUDGET;
        let url = caption_data_url(&body).filter(|_| fits)?;
        Some((url, body.len()))
    });
    let index = match inlined {
        Some((url, bytes)) => {
            captions.inlined_bytes += bytes;
            captions.inlined.push(url);
            Some(captions.inlined.len() - 1)
        }
        None => {
            http::note("MegaPlay: caption track skipped");
            None
        }
    };
    captions.tracks.insert(file.to_string(), index);
    index
}

/// Returns the WebVTT data URL for a caption body, or `None` when the body is not WebVTT or
/// is over [`CAPTION_LIMIT`].
fn caption_data_url(body: &[u8]) -> Option<String> {
    (body.len() <= CAPTION_LIMIT && is_webvtt(body)).then(|| vtt_data_url(body))
}

/// Returns true when the body starts with the WebVTT signature, after an optional UTF-8
/// byte-order mark. The signature must end at a space, tab, line break, or the end of the body.
fn is_webvtt(body: &[u8]) -> bool {
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    body.strip_prefix(b"WEBVTT").is_some_and(|rest| {
        rest.first()
            .is_none_or(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
    })
}

fn vtt_data_url(body: &[u8]) -> String {
    format!(
        "data:text/vtt;charset=utf-8;base64,{}",
        STANDARD.encode(body)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Canned;
    use crate::http::Failure;
    use serde_json::json;

    const EMBED_URL: &str = "https://megaplay.buzz/stream/s-2/2142/sub";
    const DUB_EMBED_URL: &str = "https://megaplay.buzz/stream/s-2/2142/dub";
    const EMBED_HTML: &str = r#"<html><div id="megaplay-player" data-id="2222"></div></html>"#;
    const SOURCES_SUB: &str = "https://megaplay.buzz/stream/getSources?id=2222&type=sub";
    const SOURCES_DUB: &str = "https://megaplay.buzz/stream/getSources?id=2222&type=dub";

    fn sources(tracks: serde_json::Value) -> String {
        json!({ "sources": { "file": "https://cdn.example/master.m3u8" }, "tracks": tracks })
            .to_string()
    }

    /// One language's stream through the staged calls, as `language_videos` runs them after the
    /// hop page. Blocks and failures come back as the call would report them.
    fn extract<N: Transport>(
        net: &N,
        embed_url: &str,
        embed_html: &str,
        lang: Lang,
        quality: &str,
        captions: &mut CaptionCache,
    ) -> Result<Vec<Video>, Failure> {
        let sources = sources_url(embed_html, lang)?;
        let response = http::get(
            net,
            Upstream::MegaPlay,
            &sources,
            &[
                ("Referer", embed_url),
                ("X-Requested-With", "XMLHttpRequest"),
            ],
        )?;
        let stream = Stream::from_sources(&response.body, opener(net, embed_html))?;
        let files: Vec<&str> = stream.caption_files().collect();
        let mut indices = resolve_captions(net, &files, captions).into_iter();
        Ok(vec![stream.into_video(quality, &mut indices, captions)])
    }

    #[test]
    fn a_wrapper_page_names_the_player_it_frames() {
        let wrapper = concat!(
            r#"<iframe id="stage"></iframe><script>var o="https://megaplay.buzz";"#,
            r#"f.src="https://megaplay.buzz/stream/s-2/2142/sub";</script>"#
        );
        assert_eq!(
            framed_player(wrapper).as_deref(),
            Some("https://megaplay.buzz/stream/s-2/2142/sub")
        );
        assert_eq!(framed_player(EMBED_HTML), None);
        assert_eq!(
            framed_player(r#"f.src="https://evil.example/stream/s-2/1/sub""#),
            None
        );
    }

    #[test]
    fn player_id_is_read_from_the_megaplay_player_element() {
        let html = concat!(
            r#"<div class="decoy" data-id="111"></div>"#,
            r#"<div id="megaplay-player" class="player" data-id="2222" data-x="y"></div>"#
        );
        assert_eq!(find_player_id(html).as_deref(), Some("2222"));
    }

    #[test]
    fn player_id_falls_back_to_an_element_with_data_realid() {
        let html = concat!(
            r#"<div class="other" data-id="999"></div>"#,
            r#"<div data-id="3333" data-realid="4444"></div>"#
        );
        assert_eq!(find_player_id(html).as_deref(), Some("3333"));
    }

    #[test]
    fn player_id_must_be_numeric() {
        let html = r#"<div id="megaplay-player" data-id="abc"></div>"#;
        assert_eq!(find_player_id(html), None);
    }

    #[test]
    fn embed_url_uses_the_s2_route() {
        assert_eq!(
            embed_url("2142", Lang::Dub),
            "https://megaplay.buzz/stream/s-2/2142/dub"
        );
        assert_eq!(
            embed_url("2142", Lang::Sub),
            "https://megaplay.buzz/stream/s-2/2142/sub"
        );
    }

    fn no_key(_: &str) -> Result<String, Error> {
        panic!("a plain response needs no key");
    }

    #[test]
    fn plain_sources_object_and_array_both_resolve_the_file() {
        let object = json!({ "sources": { "file": "https://cdn.example/object.m3u8" } });
        let array = json!({ "sources": [{ "file": "https://cdn.example/array.m3u8" }] });
        assert_eq!(
            file_url(&object, no_key).expect("object").as_str(),
            "https://cdn.example/object.m3u8"
        );
        assert_eq!(
            file_url(&array, no_key).expect("array").as_str(),
            "https://cdn.example/array.m3u8"
        );
    }

    #[test]
    fn enc_sealed_with_the_known_key_resolves_without_any_script_or_request() {
        let net = Canned::new();
        let enc = player_key::seal_with_known_key("https://cdn.example/master.m3u8");
        let body = json!({ "enc": enc, "tracks": [] }).to_string();
        let stream = Stream::from_sources(body.as_bytes(), opener(&net, EMBED_HTML))
            .expect("the known key opens it");
        assert_eq!(stream.file, "https://cdn.example/master.m3u8");
        assert!(net.requests().is_empty(), "no player script was fetched");
    }

    #[test]
    fn a_changed_key_on_a_host_without_scripts_asks_for_an_update_and_sends_nothing() {
        // Native tests have no host, which is what an older Ito looks like.
        let net = Canned::new();
        let enc = STANDARD.encode([7u8; 32]);
        let body = json!({ "enc": enc }).to_string();
        let error = Stream::from_sources(body.as_bytes(), opener(&net, EMBED_HTML))
            .err()
            .expect("the known key no longer opens it");
        assert!(error.to_string().contains("update Ito"), "{error}");
        assert!(net.requests().is_empty());
    }

    #[test]
    fn a_response_with_neither_sources_nor_enc_has_no_file() {
        let error = file_url(&json!({ "tracks": [] }), no_key).expect_err("no file");
        assert!(error.to_string().contains("no file"), "{error}");
    }

    #[test]
    fn extract_uses_the_caller_quality_label_and_the_shared_playback_headers() {
        let net = Canned::new().on(SOURCES_SUB, 200, sources(json!([])));
        let videos = extract(
            &net,
            EMBED_URL,
            EMBED_HTML,
            Lang::Sub,
            "Auto SUB Ryu",
            &mut CaptionCache::new(),
        )
        .expect("sub stream");
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].quality, "Auto SUB Ryu");
        let headers = videos[0].headers.as_ref().expect("playback headers");
        assert_eq!(
            headers.get("User-Agent").map(String::as_str),
            Some(USER_AGENT)
        );
        assert_eq!(
            headers.get("Origin").map(String::as_str),
            Some("https://megaplay.buzz")
        );
    }

    #[test]
    fn captions_are_fetched_once_and_only_valid_webvtt_within_the_cap_is_inlined() {
        let oversized = format!("WEBVTT\n{}", "x".repeat(CAPTION_LIMIT));
        let tracks = json!([
            { "kind": "captions", "file": "https://megaplay.buzz/cc/en.vtt", "label": "English" },
            { "kind": "captions", "file": "https://megaplay.buzz/cc/html.vtt", "label": "Html" },
            { "kind": "captions", "file": "https://megaplay.buzz/cc/big.vtt", "label": "Big" },
            { "kind": "captions", "file": "https://megaplay.buzz/cc/gone.vtt", "label": "Gone" },
            { "kind": "thumbnails", "file": "https://megaplay.buzz/cc/thumbs.vtt", "label": "Thumbs" }
        ]);
        let net = Canned::new()
            .on(SOURCES_SUB, 200, sources(tracks.clone()))
            .on(SOURCES_DUB, 200, sources(tracks))
            .on(
                "https://megaplay.buzz/cc/en.vtt",
                200,
                "WEBVTT\n\n00:00.000 --> 00:01.000\nHi\n",
            )
            .on(
                "https://megaplay.buzz/cc/html.vtt",
                200,
                "<html>not captions</html>",
            )
            .on("https://megaplay.buzz/cc/big.vtt", 200, oversized);
        let mut captions = CaptionCache::new();
        let sub = extract(
            &net,
            EMBED_URL,
            EMBED_HTML,
            Lang::Sub,
            "Auto SUB Ryu",
            &mut captions,
        )
        .expect("sub stream");
        let dub = extract(
            &net,
            DUB_EMBED_URL,
            EMBED_HTML,
            Lang::Dub,
            "Auto DUB Ryu",
            &mut captions,
        )
        .expect("dub stream");

        for video in sub.iter().chain(&dub) {
            let subs = video.subtitles.as_deref().expect("subtitles");
            let languages: Vec<&str> = subs.iter().map(|track| track.language.as_str()).collect();
            assert_eq!(languages, ["English", "Off"]);
            assert!(
                subs.iter()
                    .all(|track| track.url.starts_with("data:text/vtt"))
            );
        }
        for url in [
            "https://megaplay.buzz/cc/en.vtt",
            "https://megaplay.buzz/cc/html.vtt",
            "https://megaplay.buzz/cc/big.vtt",
            "https://megaplay.buzz/cc/gone.vtt",
        ] {
            assert_eq!(net.sent_to(url), 1, "{url} fetched more than once");
        }
        assert_eq!(net.sent_to("https://megaplay.buzz/cc/thumbs.vtt"), 0);
    }

    #[test]
    fn caption_requests_carry_the_megaplay_origin_referer_and_user_agent() {
        let net = Canned::new()
            .on(
                SOURCES_SUB,
                200,
                sources(json!([{ "kind": "captions", "file": "https://megaplay.buzz/cc/en.vtt", "label": "English" }])),
            )
            .on("https://megaplay.buzz/cc/en.vtt", 200, "WEBVTT\n");
        extract(
            &net,
            EMBED_URL,
            EMBED_HTML,
            Lang::Sub,
            "Auto SUB Ryu",
            &mut CaptionCache::new(),
        )
        .expect("sub stream");
        let request = net
            .requests()
            .into_iter()
            .find(|sent| sent.url == "https://megaplay.buzz/cc/en.vtt")
            .expect("caption request");
        assert_eq!(request.header("Origin"), Some("https://megaplay.buzz"));
        assert_eq!(request.header("Referer"), Some("https://megaplay.buzz/"));
        assert_eq!(request.header("User-Agent"), Some(USER_AGENT));
    }

    #[test]
    fn a_blocked_caption_drops_its_track_and_the_stream_still_plays() {
        let net = Canned::new()
            .on(
                SOURCES_SUB,
                200,
                sources(json!([{ "kind": "captions", "file": "https://megaplay.buzz/cc/en.vtt", "label": "English" }])),
            )
            .on("https://megaplay.buzz/cc/en.vtt", 403, "");
        let videos = extract(
            &net,
            EMBED_URL,
            EMBED_HTML,
            Lang::Sub,
            "Auto SUB Ryu",
            &mut CaptionCache::new(),
        )
        .expect("the stream still plays");
        let subs = videos[0].subtitles.as_deref().expect("subtitles");
        let languages: Vec<&str> = subs.iter().map(|track| track.language.as_str()).collect();
        assert_eq!(languages, ["Off"]);
    }

    #[test]
    fn tracks_past_the_track_budget_are_dropped_and_the_stream_still_plays() {
        let files: Vec<String> = (0..=CAPTION_TRACK_BUDGET)
            .map(|i| format!("https://megaplay.buzz/cc/t{i}.vtt"))
            .collect();
        let tracks: Vec<serde_json::Value> = files
            .iter()
            .enumerate()
            .map(|(i, file)| json!({ "kind": "captions", "file": file, "label": format!("Track {i}") }))
            .collect();
        let mut net = Canned::new().on(SOURCES_SUB, 200, sources(json!(tracks)));
        for file in &files {
            net = net.on(file, 200, "WEBVTT\n\n00:00.000 --> 00:01.000\nHi\n");
        }
        let videos = extract(
            &net,
            EMBED_URL,
            EMBED_HTML,
            Lang::Sub,
            "Auto SUB Ryu",
            &mut CaptionCache::new(),
        )
        .expect("the stream still plays");
        let subs = videos[0].subtitles.as_deref().expect("subtitles");
        assert_eq!(subs.len(), CAPTION_TRACK_BUDGET + 1, "tracks plus Off");
        assert_eq!(subs.last().map(|s| s.language.as_str()), Some("Off"));
        assert_eq!(net.sent_to(&files[CAPTION_TRACK_BUDGET]), 0);
    }

    #[test]
    fn tracks_past_the_byte_budget_are_dropped_and_the_stream_still_plays() {
        let body = format!("WEBVTT\n{}", "x".repeat(CAPTION_LIMIT - "WEBVTT\n".len()));
        let fitting = CAPTION_BYTE_BUDGET / CAPTION_LIMIT;
        let files: Vec<String> = (0..=fitting)
            .map(|i| format!("https://megaplay.buzz/cc/big{i}.vtt"))
            .collect();
        let tracks: Vec<serde_json::Value> = files
            .iter()
            .map(|file| json!({ "kind": "captions", "file": file, "label": "Big" }))
            .collect();
        let mut net = Canned::new().on(SOURCES_SUB, 200, sources(json!(tracks)));
        for file in &files {
            net = net.on(file, 200, body.clone());
        }
        let videos = extract(
            &net,
            EMBED_URL,
            EMBED_HTML,
            Lang::Sub,
            "Auto SUB Ryu",
            &mut CaptionCache::new(),
        )
        .expect("the stream still plays");
        let subs = videos[0].subtitles.as_deref().expect("subtitles");
        assert_eq!(
            subs.len(),
            fitting + 1,
            "tracks that fit the byte budget plus Off"
        );
    }

    #[test]
    fn a_caption_is_inlined_up_to_the_cap_and_no_further() {
        let mut at_cap = b"WEBVTT\n".to_vec();
        at_cap.resize(CAPTION_LIMIT, b'x');
        assert!(caption_data_url(&at_cap).is_some());
        at_cap.push(b'x');
        assert!(caption_data_url(&at_cap).is_none());
    }

    #[test]
    fn only_a_webvtt_signature_passes_validation() {
        assert!(is_webvtt(b"WEBVTT\n\n"));
        assert!(is_webvtt(b"WEBVTT"));
        assert!(is_webvtt(b"\xEF\xBB\xBFWEBVTT\r\n"));
        assert!(!is_webvtt(b"WEBVTTX"));
        assert!(!is_webvtt(b"<html>WEBVTT</html>"));
        assert!(!is_webvtt(b""));
    }
}
