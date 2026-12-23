use crate::player_key::{self, Live, Page};
use base64::Engine;
use ito_rs::{
    Error,
    models::anime::{Subtitle, Video},
    net::{NetResponse, Request},
};
use std::collections::HashMap;

/// The User-Agent every megaplay request sends.
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0";

/// The request for a megaplay embed page. `referer` is the site that embeds the player.
pub fn embed_request(embed_url: &str, referer: &str) -> Request {
    let mut request = Request::get(embed_url);
    request
        .header("User-Agent", USER_AGENT)
        .header("Referer", referer);
    request
}

/// The getSources URL for the player on an embed page. `None` when the embed failed or the page
/// has no player id.
pub fn sources_url(embed_url: &str, embed: &NetResponse) -> Option<String> {
    if embed.status != 200 {
        ito_rs::host::print(&format!(
            "MegaPlay: Failed to fetch embed, status {}",
            embed.status
        ));
        return None;
    }

    let html = String::from_utf8_lossy(&embed.body);
    let mut player_id = None;
    if let Some(start) = html.find("data-id=\"") {
        let after_start = &html[start + 9..];
        if let Some(end) = after_start.find('"') {
            player_id = Some(&after_start[..end]);
        }
    }
    let Some(player_id) = player_id else {
        ito_rs::host::print(&format!(
            "MegaPlay: No player id in embed page: {}",
            embed_url
        ));
        return None;
    };

    let mut api_url = format!("{}/stream/getSources?id={}", base_url(embed_url), player_id);
    let suffix = type_suffix(embed_url);
    if matches!(suffix, "sub" | "hsub" | "dub") {
        api_url.push_str(&format!("&type={}", suffix));
    }
    Some(api_url)
}

/// The request for a getSources URL. `embed_url` is its Referer.
pub fn sources_request(api_url: &str, embed_url: &str) -> Request {
    let mut request = Request::get(api_url);
    request
        .header("User-Agent", USER_AGENT)
        .header("Referer", embed_url)
        .header("X-Requested-With", "XMLHttpRequest");
    request
}

/// A playable stream read from its getSources response.
pub struct Stream {
    file_url: String,
    /// `(file, label)` for each caption track, in the order the response lists them.
    tracks: Vec<(String, String)>,
    base_url: String,
}

/// Why a server gave no stream. Either way that server is skipped, but a key that could not be
/// read is reported when no other server gave a stream.
#[derive(Debug)]
pub enum Skipped {
    /// The response failed, was not JSON, or names no file.
    Response,
    /// The response is encrypted and its key could not be read.
    Key(Error),
}

/// Downloads the player's scripts from `origin`, together: one entry per URL, `None` for a script
/// that did not load.
pub type FetchScripts = dyn Fn(&str, &[String]) -> Vec<Option<Vec<u8>>>;

/// Reads the stream from a getSources response. `embed_html` is the player page, which names the
/// scripts that hold the source key, and `fetch` downloads them when the key has changed.
pub fn stream(
    embed_url: &str,
    embed_html: &str,
    response: &NetResponse,
    fetch: &FetchScripts,
) -> Result<Stream, Skipped> {
    if response.status != 200 {
        ito_rs::host::print(&format!(
            "MegaPlay: API returned status {}",
            response.status
        ));
        return Err(Skipped::Response);
    }
    let json: serde_json::Value =
        serde_json::from_slice(&response.body).map_err(|_| Skipped::Response)?;

    // Extract file url: plain `sources` (older responses) or encrypted `enc`
    let plain = match json.get("sources") {
        Some(serde_json::Value::Array(sources)) => sources
            .first()
            .and_then(|s| s.get("file"))
            .and_then(|f| f.as_str())
            .map(str::to_string),
        Some(serde_json::Value::Object(sources)) => sources
            .get("file")
            .and_then(|f| f.as_str())
            .map(str::to_string),
        _ => None,
    };
    let file_url = match (plain, json.get("enc").and_then(|e| e.as_str())) {
        (Some(file), _) => file,
        (None, Some(enc)) => decrypt(embed_url, embed_html, enc, fetch).map_err(Skipped::Key)?,
        (None, None) => {
            ito_rs::host::print("MegaPlay: No file URL found in response.");
            return Err(Skipped::Response);
        }
    };

    // Hard-subbed streams have their captions in the picture, so there are no tracks to fetch.
    let tracks = if type_suffix(embed_url) == "hsub" {
        Vec::new()
    } else {
        caption_tracks(&json)
    };
    Ok(Stream {
        file_url,
        tracks,
        base_url: base_url(embed_url).to_string(),
    })
}

/// The `(file, label)` of each caption or subtitle track, in order.
fn caption_tracks(json: &serde_json::Value) -> Vec<(String, String)> {
    json.get("tracks")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
        .filter_map(|track| {
            let kind = track.get("kind").and_then(|k| k.as_str())?;
            if kind != "captions" && kind != "subtitles" {
                return None;
            }
            let file = track.get("file").and_then(|f| f.as_str())?;
            let label = track
                .get("label")
                .and_then(|l| l.as_str())
                .unwrap_or("Unknown");
            Some((file.to_string(), label.to_string()))
        })
        .collect()
}

/// Opens an encrypted response: with the known key, or with the player's current key when that
/// has changed. `embed_html` is the player page that names the scripts holding it.
fn decrypt(
    embed_url: &str,
    embed_html: &str,
    enc: &str,
    fetch: &FetchScripts,
) -> Result<String, Error> {
    let origin = base_url(embed_url);
    let host = Live::new(crate::BASE_URL, |urls: &[String]| fetch(origin, urls));
    let page = Page {
        origin,
        html: embed_html,
    };
    player_key::decrypt(&host, &page, enc).map_err(|error| Error::Host(error.to_string()))
}

/// Downloads the player's scripts from the host's network. A script that fails is `None`.
pub fn fetch_scripts(origin: &str, urls: &[String]) -> Vec<Option<Vec<u8>>> {
    let requests: Vec<Request> = urls
        .iter()
        .map(|url| {
            let mut request = Request::get(url);
            request
                .header("User-Agent", USER_AGENT)
                .header("Referer", &format!("{origin}/"));
            request
        })
        .collect();
    Request::send_all(&requests)
        .into_iter()
        .map(|result| {
            result
                .ok()
                .filter(|response| response.status == 200)
                .map(|response| response.body)
        })
        .collect()
}

/// The URL's last path segment, without its query: the stream type for sub, hsub and dub.
fn type_suffix(embed_url: &str) -> &str {
    let url_no_query = embed_url.split('?').next().unwrap_or(embed_url);
    url_no_query.rsplit('/').next().unwrap_or("")
}

/// The origin of an embed URL: everything before `/stream/`.
fn base_url(embed_url: &str) -> &str {
    embed_url
        .split("/stream/")
        .next()
        .unwrap_or("https://megaplay.buzz")
}

impl Stream {
    /// One request per caption track, in track order.
    pub fn caption_requests(&self) -> Vec<Request> {
        self.tracks
            .iter()
            .map(|(file, _)| {
                let mut request = Request::get(file);
                request
                    .header("User-Agent", USER_AGENT)
                    .header("Origin", &self.base_url)
                    .header("Referer", &format!("{}/", self.base_url));
                request
            })
            .collect()
    }

    /// Builds the video. `captions` yields one response per track, in track order: a 200 is inlined
    /// as WebVTT, and any other outcome keeps the track's remote URL.
    pub fn into_video(
        self,
        captions: &mut impl Iterator<Item = ito_rs::Result<NetResponse>>,
    ) -> Video {
        let mut subtitles = Vec::new();
        for (file, label) in self.tracks {
            let url = match captions.next() {
                Some(Ok(res)) if res.status == 200 => {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&res.body);
                    format!("data:text/vtt;charset=utf-8;base64,{}", b64)
                }
                Some(Ok(res)) => {
                    ito_rs::host::print(&format!(
                        "MegaPlay: Failed to fetch VTT, status {}",
                        res.status
                    ));
                    file
                }
                _ => file,
            };
            subtitles.push(Subtitle {
                url,
                language: label,
                format: "vtt".to_string(),
                is_hardsub: false,
            });
        }

        let empty_vtt = "WEBVTT\n\n";
        let empty_b64 = base64::engine::general_purpose::STANDARD.encode(empty_vtt);
        subtitles.push(Subtitle {
            url: format!("data:text/vtt;charset=utf-8;base64,{}", empty_b64),
            language: "Off".to_string(),
            format: "vtt".to_string(),
            is_hardsub: false,
        });

        let mut headers = HashMap::new();
        headers.insert("Referer".to_string(), format!("{}/", self.base_url));
        headers.insert("Origin".to_string(), self.base_url.clone());
        headers.insert("User-Agent".to_string(), USER_AGENT.to_string());

        Video {
            url: self.file_url,
            quality: "Auto".to_string(), // we can fetch m3u8 and parse qualities if we want, but "Auto" is often fine for HLS
            headers: Some(headers),
            audio_tracks: None,
            subtitles: Some(subtitles),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const EMBED_URL: &str = "https://megaplay.buzz/stream/s-2/2142/sub";
    const EMBED_HTML: &str =
        r#"<script src="https://megaplay.buzz/lib/e1-player.min.js?v=1"></script>"#;
    const FILE: &str = "https://cdn.example/master.m3u8";

    fn no_fetch(_: &str, _: &[String]) -> Vec<Option<Vec<u8>>> {
        panic!("no script should be fetched");
    }

    fn answer(body: serde_json::Value) -> NetResponse {
        NetResponse {
            status: 200,
            headers: HashMap::new(),
            body: body.to_string().into_bytes(),
        }
    }

    #[test]
    fn enc_sealed_with_the_known_key_gives_its_file_without_any_script() {
        let enc = player_key::seal_with_known_key(FILE);
        let stream = stream(
            EMBED_URL,
            EMBED_HTML,
            &answer(json!({ "enc": enc })),
            &no_fetch,
        )
        .expect("stream");
        assert_eq!(stream.file_url, FILE);
    }

    #[test]
    fn a_plain_sources_response_needs_no_key() {
        let body = json!({ "sources": { "file": FILE } });
        let stream = stream(EMBED_URL, EMBED_HTML, &answer(body), &no_fetch).expect("stream");
        assert_eq!(stream.file_url, FILE);
    }

    #[test]
    fn a_changed_key_on_a_host_without_scripts_is_a_key_error_not_a_bad_response() {
        // Native tests have no host, which is what an older Ito looks like.
        let enc = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let Err(Skipped::Key(error)) = stream(
            EMBED_URL,
            EMBED_HTML,
            &answer(json!({ "enc": enc })),
            &no_fetch,
        ) else {
            panic!("expected a key error");
        };
        assert!(error.to_string().contains("update Ito"), "{error}");
    }

    #[test]
    fn a_response_with_neither_sources_nor_enc_is_skipped() {
        let skipped = stream(EMBED_URL, EMBED_HTML, &answer(json!({})), &no_fetch);
        assert!(matches!(skipped, Err(Skipped::Response)));
    }
}
