//! Request signing for the site's `/api/v2` endpoints.
//!
//! Every request carries a trailing `vrf` query parameter. It is
//! `prefix.step.mac`, where `step` is the current ten-minute window in lowercase base 36 and `mac`
//! is the URL-safe, unpadded base64 of the first twelve bytes of
//! `HMAC-SHA-256(key, step + "\n" + input)`. The input is the request path (with the `/api/v2`
//! prefix), then `?` and the query exactly as it is sent, without `vrf`.
//!
//! The key and the prefix rotate with the site's builds and come from [`crate::keys`]; nothing in
//! this module is key material.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Length of one signing window in seconds.
pub const STEP_SECONDS: i64 = 600;
/// Bytes of the MAC kept in the `vrf` value.
const MAC_BYTES: usize = 12;

/// The signing window containing `unix` seconds, in lowercase base 36.
pub fn step(unix: i64) -> String {
    let mut value = unix.div_euclid(STEP_SECONDS).max(0) as u64;
    if value == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize]);
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).expect("base 36 digits are ASCII")
}

/// The MAC segment of a `vrf` value.
pub fn mac(key: &[u8], step: &str, input: &str) -> Option<String> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).ok()?;
    mac.update(step.as_bytes());
    mac.update(b"\n");
    mac.update(input.as_bytes());
    let digest = mac.finalize().into_bytes();
    Some(URL_SAFE_NO_PAD.encode(&digest[..MAC_BYTES]))
}

/// The complete `vrf` value for `input` in the window `step`.
pub fn vrf(key: &[u8], prefix: &str, step: &str, input: &str) -> Option<String> {
    Some(format!("{prefix}.{step}.{}", mac(key, step, input)?))
}

/// The signed input for a request: the path, then `?` and the query when there is one. A request
/// without parameters signs the bare path.
pub fn input(path: &str, query: &str) -> String {
    if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    }
}

/// Percent-encodes everything except RFC 3986 unreserved characters. Nothing else stays literal, so
/// no layer between the plugin and the server can change the text that was signed.
fn escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The query text for `params`, in the order given.
pub fn query<K: AsRef<str>, V: AsRef<str>>(params: &[(K, V)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{}={}", escape(key.as_ref()), escape(value.as_ref())))
        .collect::<Vec<_>>()
        .join("&")
}

/// The pieces of a signed URL's path and query that matter for checking a signature.
#[derive(Debug, PartialEq, Eq)]
pub struct SignedUrl {
    /// The path and query before the `vrf` parameter, without a trailing `?` or `&`.
    pub path: String,
    /// The query before the `vrf` parameter (empty when `vrf` is the only parameter).
    pub query: String,
    pub prefix: String,
    pub step: String,
    pub mac: String,
}

/// Splits a request URL (absolute or origin-relative) at its trailing `vrf` parameter.
pub fn split_signed(url: &str) -> Option<SignedUrl> {
    let without_fragment = url.split('#').next()?;
    let after_scheme = without_fragment
        .strip_prefix("https://")
        .or_else(|| without_fragment.strip_prefix("http://"))
        .map(|rest| rest.find('/').map_or("", |slash| &rest[slash..]))
        .unwrap_or(without_fragment);
    let (path, query) = after_scheme.split_once('?')?;
    let (query, vrf) = match query.rfind("&vrf=") {
        Some(at) => (&query[..at], &query[at + 5..]),
        None => (
            "",
            query
                .strip_prefix("vrf=")
                .filter(|rest| !rest.contains('&'))?,
        ),
    };
    let mut parts = vrf.split('.');
    let (prefix, step, mac) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || prefix.is_empty() || step.is_empty() || mac.is_empty() {
        return None;
    }
    Some(SignedUrl {
        path: path.to_string(),
        query: query.to_string(),
        prefix: prefix.to_string(),
        step: step.to_string(),
        mac: mac.to_string(),
    })
}

/// Parses an HTTP `Date` header (`Sun, 06 Nov 1994 08:49:37 GMT`) into Unix seconds.
pub fn parse_http_date(value: &str) -> Option<i64> {
    let mut parts = value.trim().split_ascii_whitespace();
    let _weekday = parts.next()?;
    let day: i64 = parts.next()?.parse().ok()?;
    let month_name = parts.next()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| name.eq_ignore_ascii_case(month_name))? as i64
        + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next()?.parse().ok()?;
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 || year < 1970 {
        return None;
    }
    // Days since the epoch for a proleptic Gregorian date.
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic values: the key and prefix are made up for these tests.
    const KEY: &[u8] = b"0123456789abcdef0123456789abcdef";

    #[test]
    fn step_is_the_ten_minute_window_in_base_36() {
        assert_eq!(step(0), "0");
        assert_eq!(step(599), "0");
        assert_eq!(step(600), "1");
        assert_eq!(step(600 * 36), "10");
        assert_eq!(step(600 * 36 + 599), "10");
        // 1_700_000_000 / 600 = 2_833_333, which is "1oq7p" in base 36.
        assert_eq!(step(1_700_000_000), "1oq7p");
    }

    #[test]
    fn vrf_is_prefix_step_and_truncated_mac() {
        let value = vrf(KEY, "pfx", "1oq7p", "/api/v2/titles?limit=1").unwrap();
        let mut parts = value.split('.');
        assert_eq!(parts.next(), Some("pfx"));
        assert_eq!(parts.next(), Some("1oq7p"));
        let mac = parts.next().unwrap();
        // 12 bytes of URL-safe base64 without padding.
        assert_eq!(mac.len(), 16);
        assert!(
            mac.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_eq!(parts.next(), None);
    }

    #[test]
    fn mac_changes_with_every_input() {
        let base = mac(KEY, "1oq7p", "/api/v2/titles?limit=1").unwrap();
        assert_ne!(base, mac(KEY, "1uvny", "/api/v2/titles?limit=1").unwrap());
        assert_ne!(base, mac(KEY, "1oq7p", "/api/v2/titles?limit=2").unwrap());
        assert_ne!(
            base,
            mac(
                b"another key of the same length..",
                "1oq7p",
                "/api/v2/titles?limit=1"
            )
            .unwrap()
        );
        assert_eq!(base, mac(KEY, "1oq7p", "/api/v2/titles?limit=1").unwrap());
    }

    #[test]
    fn mac_matches_an_independent_hmac_implementation() {
        // Computed outside this crate: HMAC-SHA-256(KEY, "1oq7p\n/api/v2/titles?limit=1"),
        // first 12 bytes, URL-safe base64 without padding.
        assert_eq!(
            mac(KEY, "1oq7p", "/api/v2/titles?limit=1").unwrap(),
            "I4f8Sf-HhICd7nAc"
        );
    }

    #[test]
    fn a_request_without_parameters_signs_the_bare_path() {
        assert_eq!(input("/api/v2/x", ""), "/api/v2/x");
        assert_eq!(input("/api/v2/x", "a=1"), "/api/v2/x?a=1");
    }

    #[test]
    fn queries_keep_only_unreserved_characters_literal() {
        let params = [("genres_in[]", "1"), ("keyword", "one piece, a:b+c")];
        assert_eq!(
            query(&params),
            "genres_in%5B%5D=1&keyword=one%20piece%2C%20a%3Ab%2Bc"
        );
        assert_eq!(query(&[("k", "é&=#")]), "k=%C3%A9%26%3D%23");
        assert_eq!(query::<&str, &str>(&[]), "");
    }

    #[test]
    fn signed_urls_split_into_their_parts() {
        let url =
            "https://mangafire.to/api/v2/titles?keyword=one&limit=1&vrf=pfx.1oq7p.AAAAAAAAAAAAAAAA";
        let parts = split_signed(url).unwrap();
        assert_eq!(parts.path, "/api/v2/titles");
        assert_eq!(parts.query, "keyword=one&limit=1");
        assert_eq!(
            (
                parts.prefix.as_str(),
                parts.step.as_str(),
                parts.mac.as_str()
            ),
            ("pfx", "1oq7p", "AAAAAAAAAAAAAAAA")
        );
        let bare = split_signed("/api/v2/filter-options?vrf=pfx.1oq7p.AAAA").unwrap();
        assert_eq!(
            (bare.path.as_str(), bare.query.as_str()),
            ("/api/v2/filter-options", "")
        );
        assert!(split_signed("https://mangafire.to/api/v2/titles?limit=1").is_none());
        assert!(split_signed("https://mangafire.to/api/v2/titles?vrf=a.b").is_none());
        assert!(split_signed("https://mangafire.to/api/v2/titles?vrf=a.b.c.d").is_none());
    }

    #[test]
    fn http_dates_become_unix_seconds() {
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("Tue, 29 Feb 2000 12:00:00 GMT"),
            Some(951_825_600)
        );
        assert_eq!(
            parse_http_date("Tue, 14 Nov 2023 22:13:20 GMT"),
            Some(1_700_000_000)
        );
        assert_eq!(parse_http_date("not a date"), None);
        assert_eq!(parse_http_date("Sun, 32 Nov 1994 08:49:37 GMT"), None);
    }
}
