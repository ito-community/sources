//! HTTP access to Siren Scans and its image CDN.

use ito_rs::net::Request;
use ito_rs::{Error, Result};

/// Site origin. Every path passed to [`get`] is relative to it.
pub const ORIGIN: &str = "https://sirenscans.net";
/// Image CDN. Covers and chapter pages are served from here without a Referer.
pub const CDN_ORIGIN: &str = "https://cdn.meowing.org";
const WSRV_PREFIX: &str = "https://wsrv.nl/?url=";
const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Fetches `path` (starting with `/`) from the site and returns the UTF-8 body.
pub fn get(path: &str) -> Result<String> {
    let response = Request::get(format!("{ORIGIN}{path}")).send()?;
    if let Some(error) = status_error(response.status, &response.body) {
        return Err(error);
    }
    String::from_utf8(response.body)
        .map_err(|_| Error::Server("Siren Scans returned a non-UTF-8 response".into()))
}

fn status_error(status: i32, body: &[u8]) -> Option<Error> {
    if (400..).contains(&status) && is_challenge(body) {
        return Some(Error::NeedsLogin(
            "Complete the Siren Scans verification in the browser".into(),
        ));
    }
    match status {
        200..=299 => None,
        401 => Some(Error::NeedsLogin(
            "Sign in to Siren Scans in the browser".into(),
        )),
        404 => Some(Error::NotFound("Siren Scans page was not found".into())),
        _ => Some(Error::Server(format!("Siren Scans returned HTTP {status}"))),
    }
}

fn is_challenge(body: &[u8]) -> bool {
    let html = String::from_utf8_lossy(body);
    html.contains("<title>Just a moment") || html.contains("cf-chl-")
}

/// Whether `url` is an absolute URL on the site origin.
pub fn is_site_url(url: &str) -> bool {
    url.strip_prefix(ORIGIN)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Resolves a site href (`/slug`) or same-site absolute URL to an absolute URL.
pub fn absolute_url(href: &str) -> Option<String> {
    let href = href.trim();
    if is_site_url(href) {
        return Some(href.to_owned());
    }
    (href.starts_with('/') && !href.starts_with("//") && !href.contains(char::is_whitespace))
        .then(|| format!("{ORIGIN}{href}"))
}

/// Converts a cover or image reference to its full-size CDN URL.
///
/// The site serves covers through a `wsrv.nl` resizer. The CDN object behind it is the original,
/// so the resizer is unwrapped. Returns `None` for anything that is not a CDN upload.
pub fn unwrap_cover(src: &str) -> Option<String> {
    let src = src.trim();
    let target = match src.strip_prefix(WSRV_PREFIX) {
        Some(rest) => rest.split('&').next()?,
        None => src,
    };
    let path = target
        .strip_prefix("https://")
        .unwrap_or(target)
        .strip_prefix("cdn.meowing.org/uploads/")?;
    let valid = !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    valid.then(|| format!("{CDN_ORIGIN}/uploads/{path}"))
}

/// Percent-encodes `value` for a query-string component.
pub fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_resized_covers_to_the_cdn_original() {
        assert_eq!(
            unwrap_cover("https://wsrv.nl/?url=cdn.meowing.org/uploads/aSOx0GpxeEp&w=20&q=1")
                .as_deref(),
            Some("https://cdn.meowing.org/uploads/aSOx0GpxeEp")
        );
        assert_eq!(
            unwrap_cover("https://cdn.meowing.org/uploads/abc.avif").as_deref(),
            Some("https://cdn.meowing.org/uploads/abc.avif")
        );
        assert_eq!(unwrap_cover("https://example.com/x.png"), None);
        assert_eq!(unwrap_cover("data:image/gif;base64,R0lGOD"), None);
    }

    #[test]
    fn resolves_site_hrefs_only() {
        assert_eq!(
            absolute_url("/series-chapter-6").as_deref(),
            Some("https://sirenscans.net/series-chapter-6")
        );
        assert_eq!(
            absolute_url("https://sirenscans.net/x-chapter-1").as_deref(),
            Some("https://sirenscans.net/x-chapter-1")
        );
        assert_eq!(absolute_url("//evil.example/x"), None);
        assert_eq!(absolute_url("https://evil.example/x"), None);
    }

    #[test]
    fn encodes_query_values() {
        assert_eq!(encode("youth drama&x"), "youth%20drama%26x");
        assert_eq!(encode("a-b_c.d~e"), "a-b_c.d~e");
    }
}
