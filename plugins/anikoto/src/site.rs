//! Access to Anikoto: its URLs, its requests, and the request token its own scripts send.

use base64::Engine;
use ito_rs::net::{NetResponse, Request};
use ito_rs::{Error, Result};

/// Site origin. `anikototv.to` redirects here permanently.
pub const ORIGIN: &str = "https://anikototv.bz";

/// Key of the site's `simple-hash` request token, an RC4 stream cipher.
const TOKEN_KEY: &[u8] = b"simple-hash";

/// The absolute URL of a site path (starting with `/`).
pub fn url(path: &str) -> String {
    format!("{ORIGIN}{path}")
}

/// The page of a series, which is also where its episode pages hang.
pub fn watch_url(slug: &str) -> String {
    url(&format!("/watch/{slug}"))
}

/// Percent-encodes `text` for a query string, with `+` for spaces.
pub fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte));
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// A GET request for a site path.
pub fn page_request(path: &str) -> Request {
    Request::get(url(path))
}

/// A GET request for a site path the way the site's own scripts send it.
pub fn ajax_request(path: &str) -> Request {
    let mut request = page_request(path);
    request.header("X-Requested-With", "XMLHttpRequest");
    request
}

/// Fetches a site path and returns its UTF-8 body.
pub fn get(path: &str) -> Result<String> {
    body(page_request(path).send()?)
}

/// The UTF-8 body of a successful response, or the error its status stands for.
pub fn body(response: NetResponse) -> Result<String> {
    if let Some(error) = status_error(response.status, &response.body) {
        return Err(error);
    }
    String::from_utf8(response.body)
        .map_err(|_| Error::Server("Anikoto returned a non-UTF-8 response".into()))
}

fn status_error(status: i32, body: &[u8]) -> Option<Error> {
    if (400..).contains(&status) && is_challenge(body) {
        return Some(Error::NeedsLogin(
            "Complete the Anikoto verification in the browser".into(),
        ));
    }
    match status {
        200..=299 => None,
        404 => Some(Error::NotFound("Anikoto page was not found".into())),
        _ => Some(Error::Server(format!("Anikoto returned HTTP {status}"))),
    }
}

fn is_challenge(body: &[u8]) -> bool {
    let html = String::from_utf8_lossy(body);
    html.contains("<title>Just a moment") || html.contains("cf-chl-")
}

/// The `result` of an ajax response whose `status` is 200, when it is a string of HTML. The
/// seasons endpoint answers `"result": false` for a series without other seasons.
pub fn ajax_html(body: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    if json.get("status")?.as_i64()? != 200 {
        return None;
    }
    json.get("result")?.as_str().map(str::to_owned)
}

/// The `vrf` token the site's scripts send with an episode list request: the base64 of the id
/// run through RC4 with [`TOKEN_KEY`].
pub fn vrf(value: &str) -> String {
    let mut state: [u8; 256] = std::array::from_fn(|index| index as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j
            .wrapping_add(state[i])
            .wrapping_add(TOKEN_KEY[i % TOKEN_KEY.len()]);
        state.swap(i, usize::from(j));
    }
    let (mut i, mut j) = (0u8, 0u8);
    let sealed: Vec<u8> = value
        .bytes()
        .map(|byte| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(state[usize::from(i)]);
            state.swap(usize::from(i), usize::from(j));
            let key = state[usize::from(state[usize::from(i)].wrapping_add(state[usize::from(j)]))];
            byte ^ key
        })
        .collect();
    base64::engine::general_purpose::STANDARD.encode(sealed)
}

/// The series slug of a `/watch/<slug>[/ep-<n>]` link, absolute or relative.
pub fn slug_from_href(href: &str) -> Option<String> {
    let rest = &href[href.find("/watch/")? + "/watch/".len()..];
    let slug = rest.split(['/', '?', '#']).next()?.trim();
    let valid = !slug.is_empty()
        && slug.len() <= 200
        && slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    valid.then(|| slug.to_owned())
}

/// The episode number of a `/watch/<slug>/ep-<n>` link.
pub fn episode_from_href(href: &str) -> Option<f32> {
    let rest = &href[href.find("/ep-")? + "/ep-".len()..];
    rest.split(['/', '?', '#']).next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrf_matches_the_token_the_site_script_builds() {
        // Values computed with the site's own `btoa(rc4("simple-hash", id))`.
        assert_eq!(vrf("9038"), "LtSr3Q==");
        assert_eq!(vrf(""), "");
        assert_ne!(vrf("9038"), vrf("9039"));
    }

    #[test]
    fn slugs_come_from_watch_links_of_every_shape() {
        let slug = |href| slug_from_href(href);
        let expected = Some("fool-night-faef2".to_owned());
        assert_eq!(
            slug("https://anikototv.bz/watch/fool-night-faef2"),
            expected
        );
        assert_eq!(slug("/watch/fool-night-faef2/ep-3"), expected);
        assert_eq!(
            slug("https://anikototv.to/watch/fool-night-faef2?x=1#c"),
            expected
        );
        assert_eq!(slug("/genre/action"), None);
        assert_eq!(slug("/watch/"), None);
        assert_eq!(slug("/watch/bad slug"), None);
    }

    #[test]
    fn episode_numbers_come_from_ep_links() {
        assert_eq!(episode_from_href("/watch/a-b1/ep-125"), Some(125.0));
        assert_eq!(episode_from_href("/watch/a-b1/ep-12.5?x"), Some(12.5));
        assert_eq!(episode_from_href("/watch/a-b1"), None);
    }

    #[test]
    fn queries_are_percent_encoded() {
        assert_eq!(encode("one piece"), "one+piece");
        assert_eq!(encode("a&b=é"), "a%26b%3D%C3%A9");
        assert_eq!(encode("Sci-Fi_1.0~"), "Sci-Fi_1.0~");
    }

    #[test]
    fn ajax_responses_yield_html_only_on_success() {
        assert_eq!(
            ajax_html(r#"{"status":200,"result":"<div></div>"}"#).as_deref(),
            Some("<div></div>")
        );
        assert_eq!(ajax_html(r#"{"status":200,"result":false}"#), None);
        assert_eq!(
            ajax_html(r#"{"status":500,"result":"Invalid Request."}"#),
            None
        );
        assert_eq!(ajax_html("not json"), None);
    }

    #[test]
    fn statuses_map_to_errors() {
        assert!(status_error(200, b"").is_none());
        assert!(matches!(status_error(404, b""), Some(Error::NotFound(_))));
        assert!(matches!(status_error(500, b""), Some(Error::Server(_))));
        assert!(matches!(
            status_error(403, b"<title>Just a moment...</title>"),
            Some(Error::NeedsLogin(_))
        ));
    }
}
