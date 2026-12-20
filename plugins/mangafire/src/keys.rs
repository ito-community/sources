//! The site's signing and response keys.
//!
//! The site builds a new key set with every release and keeps it inside its own obfuscated
//! script, so a plugin cannot carry it. This module reads it from a real page instead: a hidden web
//! view loads the site, re-runs the site's own client module with `SubtleCrypto.importKey`
//! observed, and sends two requests through that client. The page returns the raw key bytes it
//! imported and the signed URLs it produced. Every key is checked against those URLs before it is
//! accepted, so a wrong guess fails here rather than as a mysterious `403` later.
//!
//! Accepted material is published through the host's derived-material cache, which shares it
//! between invocations and elects one refresher; hosts without that cache fall back to a copy in
//! memory. The key bytes are never logged or put into error text.

use std::cell::RefCell;
use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ito_rs::protected::{
    self, CandidateV1, ExtractionFailureV1, ProtectedError, ProtectedErrorCode, ProtectedRequestV1,
    ProtectedValueV1,
};
use ito_rs::webview::Webview;
use ito_rs::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::BASE_URL;
use crate::sign;

/// Name of the cached material in the host's derived-material cache.
pub const RESOURCE: &str = "mangafire.keys.v1";
const DERIVED_CACHE: &str = "derived_cache_v1";

const SCRIPT: &str = r##"//# ito-async
const imported = [];
const urls = [];
const statuses = [];
const subtle = SubtleCrypto.prototype;
const originalImport = subtle.importKey;
const originalOpen = XMLHttpRequest.prototype.open;
const originalFetch = window.fetch;
const bytesOf = (data) => (ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data));
const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
const sources = [
  ...performance.getEntriesByType('resource').map((e) => e.name),
  ...Array.from(document.querySelectorAll('script[src],link[href]')).map((e) => e.src || e.href),
];
const poly = sources.find((u) => /\/polyfill-[^/?#]*\.js/.test(u));
const stateKeys = () => Object.getOwnPropertyNames(globalThis).filter((k) => {
  try {
    const v = globalThis[k];
    return v && typeof v === 'object' && Object.getPrototypeOf(v) === null && Object.keys(v).some((x) => x.startsWith('_$'));
  } catch (e) { return false; }
});
const attempt = async (fresh) => {
  if (fresh) for (const k of stateKeys()) { try { delete globalThis[k]; } catch (e) {} }
  const mod = await import(poly + '?ito=' + Date.now() + (fresh ? 'f' : 'p'));
  const client = mod.c.create({ baseURL: '/api/v2', withCredentials: true, headers: { Accept: 'application/json' } });
  client.interceptors.request.use((config) => mod.a(config, (c) => client.getUri(c)));
  try { statuses.push((await client.get('/filter-options')).status); } catch (e) { statuses.push(e && e.response ? e.response.status : 0); }
};
let failure = null;
try {
  subtle.importKey = function (format, keyData, algorithm) {
    try { if (format === 'raw') imported.push({ a: typeof algorithm === 'string' ? algorithm : String(algorithm && algorithm.name), h: hex(bytesOf(keyData)) }); } catch (e) {}
    return originalImport.apply(this, arguments);
  };
  XMLHttpRequest.prototype.open = function (method, url) { try { urls.push(String(url)); } catch (e) {} return originalOpen.apply(this, arguments); };
  window.fetch = function (input) { try { urls.push(typeof input === 'string' ? input : String((input && input.url) || input)); } catch (e) {} return originalFetch.apply(this, arguments); };
  if (!poly) throw new Error('no_client_module');
  await attempt(false);
  if (!imported.some((k) => k.h.length >= 32)) await attempt(true);
} catch (e) {
  failure = String(e && e.message ? e.message : e).slice(0, 80);
} finally {
  subtle.importKey = originalImport;
  XMLHttpRequest.prototype.open = originalOpen;
  window.fetch = originalFetch;
}
const seen = performance.getEntriesByType('resource').map((e) => e.name).filter((n) => n.includes('/api/v2/') && n.includes('vrf='));
const signed = Array.from(new Set([...urls, ...seen])).filter((u) => u.includes('vrf=')).slice(-10);
return JSON.stringify({ k: imported, u: signed, p: poly ? poly.replace(/[?#].*$/, '').split('/').pop() : null, s: statuses, e: failure });
"##;

/// What the page script returns.
#[derive(Debug, Deserialize)]
struct Harvest {
    /// Raw keys passed to `importKey`: algorithm name and lowercase hex.
    #[serde(default)]
    k: Vec<Imported>,
    /// Signed request URLs the page produced.
    #[serde(default)]
    u: Vec<String>,
    /// File name of the site's client module.
    #[serde(default)]
    p: Option<String>,
    /// HTTP status of each probe request (0 when the request failed before a response).
    #[serde(default)]
    s: Vec<serde_json::Value>,
    /// Short script failure text.
    #[serde(default)]
    e: Option<String>,
}

#[derive(Deserialize)]
struct Imported {
    a: String,
    h: String,
}

impl fmt::Debug for Imported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Imported")
            .field("a", &self.a)
            .field("h", &"[REDACTED]")
            .finish()
    }
}

/// A key set that has been checked against signed URLs the site itself produced.
#[derive(Clone)]
pub struct Keys {
    hmac: Vec<u8>,
    aes: [u8; 32],
    prefix: String,
    /// How many raw keys the page imported while the set was read; only used in diagnostics.
    seen: usize,
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keys([REDACTED])")
    }
}

#[derive(Serialize, Deserialize)]
struct Payload {
    h: String,
    a: String,
    p: String,
    #[serde(default)]
    c: usize,
}

impl Keys {
    /// The request URL for `path` (without the `/api/v2` prefix) and `params`, signed for the
    /// window containing `unix`.
    pub fn signed_url<K: AsRef<str>, V: AsRef<str>>(
        &self,
        unix: i64,
        path: &str,
        params: &[(K, V)],
    ) -> Result<String> {
        let full_path = format!("/api/v2{path}");
        let query = sign::query(params);
        let input = sign::input(&full_path, &query);
        let vrf = sign::vrf(&self.hmac, &self.prefix, &sign::step(unix), &input)
            .ok_or_else(|| Error::Host("MangaFire signing key is unusable".into()))?;
        let joiner = if query.is_empty() { "?" } else { "&" };
        let question = if query.is_empty() { "" } else { "?" };
        Ok(format!(
            "{BASE_URL}{full_path}{question}{query}{joiner}vrf={vrf}"
        ))
    }

    /// The AES-256-GCM key for encrypted response bodies.
    pub fn response_key(&self) -> &[u8; 32] {
        &self.aes
    }

    /// Facts about how these keys were obtained, for error text. Never key material.
    pub fn describe(&self) -> String {
        format!(
            "{} keys harvested, signed-URL match ok, prefix {} chars",
            self.seen,
            self.prefix.len()
        )
    }

    fn to_payload(&self) -> String {
        serde_json::to_string(&Payload {
            h: hex_encode(&self.hmac),
            a: hex_encode(&self.aes),
            p: self.prefix.clone(),
            c: self.seen,
        })
        .expect("payload serializes")
    }

    fn from_payload(bytes: &[u8]) -> Option<Self> {
        let payload: Payload = serde_json::from_slice(bytes).ok()?;
        let hmac = hex_decode(&payload.h)?;
        let aes: [u8; 32] = hex_decode(&payload.a)?.try_into().ok()?;
        if hmac.is_empty() || !valid_prefix(&payload.p) {
            return None;
        }
        Some(Self {
            hmac,
            aes,
            prefix: payload.p,
            seen: payload.c,
        })
    }
}

fn valid_prefix(prefix: &str) -> bool {
    (1..=64).contains(&prefix.len())
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// Why the page's answer could not be turned into keys. Text is diagnostic and never contains
/// key bytes or URLs.
#[derive(Debug)]
pub struct KeyError {
    reason: ExtractionFailureV1,
    code: ProtectedErrorCode,
    detail: String,
}

impl KeyError {
    fn new(
        reason: ExtractionFailureV1,
        code: ProtectedErrorCode,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            reason,
            code,
            detail: detail.into(),
        }
    }

    fn invalid(detail: impl Into<String>) -> Self {
        Self::new(
            ExtractionFailureV1::InvalidMaterial,
            ProtectedErrorCode::CandidateInvalid,
            detail,
        )
    }
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

/// Keys built from a page result together with the site build they belong to.
#[derive(Debug)]
struct Extracted {
    keys: Keys,
    build: Option<String>,
}

/// Validates the page's answer: finds the HMAC key that reproduces a signed URL the site made,
/// takes the prefix from that URL, and pairs it with the AES key.
fn extract(raw: &str) -> std::result::Result<Extracted, KeyError> {
    let harvest: Harvest = serde_json::from_str(raw)
        .map_err(|_| KeyError::invalid("the web page returned unreadable key data"))?;
    let summary = || {
        format!(
            "{} keys, {} signed URLs, probe statuses {}{}",
            harvest.k.len(),
            harvest.u.len(),
            serde_json::Value::Array(harvest.s.clone()),
            harvest
                .e
                .as_deref()
                .map(|e| format!(", script error: {e}"))
                .unwrap_or_default()
        )
    };
    let decoded: Vec<(&str, Vec<u8>)> = harvest
        .k
        .iter()
        .filter_map(|key| Some((key.a.as_str(), hex_decode(&key.h)?)))
        .filter(|(_, bytes)| !bytes.is_empty())
        .collect();
    let aes = decoded
        .iter()
        .rev()
        .find(|(algorithm, bytes)| {
            algorithm.to_ascii_uppercase().starts_with("AES") && bytes.len() == 32
        })
        .map(|(_, bytes)| <[u8; 32]>::try_from(bytes.as_slice()).expect("length checked"));
    let Some(aes) = aes else {
        return Err(KeyError::new(
            ExtractionFailureV1::ModuleUnsupported,
            ProtectedErrorCode::CandidateInvalid,
            format!("no response key was imported ({})", summary()),
        ));
    };
    let signed: Vec<sign::SignedUrl> = harvest
        .u
        .iter()
        .filter_map(|u| sign::split_signed(u))
        .collect();
    let verified = decoded
        .iter()
        .filter(|(algorithm, _)| !algorithm.to_ascii_uppercase().starts_with("AES"))
        .find_map(|(_, key)| {
            signed
                .iter()
                .find(|url| reproduces(key, url))
                .map(|url| (key.clone(), url.prefix.clone()))
        });
    let Some((hmac, prefix)) = verified else {
        return Err(KeyError::new(
            ExtractionFailureV1::ModuleUnsupported,
            ProtectedErrorCode::CandidateInvalid,
            format!(
                "no imported key reproduces a signed request ({})",
                summary()
            ),
        ));
    };
    if !valid_prefix(&prefix) {
        return Err(KeyError::invalid(
            "the signing prefix has an unexpected shape",
        ));
    }
    Ok(Extracted {
        keys: Keys {
            hmac,
            aes,
            prefix,
            seen: harvest.k.len(),
        },
        build: harvest.p.as_deref().and_then(build_stamp),
    })
}

/// Whether `key` reproduces the MAC of a URL the site signed.
fn reproduces(key: &[u8], url: &sign::SignedUrl) -> bool {
    let input = sign::input(&url.path, &url.query);
    sign::mac(key, &url.step, &input).as_deref() == Some(url.mac.as_str())
}

/// The build stamp in the client module's file name (`polyfill-<stamp><hash>.js`): the first eight
/// characters after the name, shared by every file of one site build and increasing between builds.
fn build_stamp(file_name: &str) -> Option<String> {
    let rest = file_name.strip_prefix("polyfill-")?;
    let stamp: String = rest
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    (stamp.len() == 8).then(|| stamp.to_ascii_lowercase())
}

/// Canonical unsigned big-endian bytes of a base-36 number, as lowercase hex.
fn build_order(stamp: &str) -> Option<String> {
    let mut bytes = vec![0u8];
    for digit in stamp.bytes() {
        let mut carry = match digit {
            b'0'..=b'9' => u16::from(digit - b'0'),
            b'a'..=b'z' => u16::from(digit - b'a' + 10),
            _ => return None,
        };
        for byte in bytes.iter_mut().rev() {
            let next = u16::from(*byte) * 36 + carry;
            *byte = next as u8;
            carry = next >> 8;
        }
        if carry != 0 {
            bytes.insert(0, carry as u8);
        }
    }
    Some(hex_encode(&bytes))
}

/// Loads the site in a web view and reads its keys.
fn harvest() -> std::result::Result<Extracted, KeyError> {
    let page_failed = |detail: &str, error: Error| {
        let code = match error {
            Error::Unsupported => ProtectedErrorCode::CapabilityUnavailable,
            _ => ProtectedErrorCode::NavigationRefused,
        };
        KeyError::new(ExtractionFailureV1::DiscoveryFailed, code, detail)
    };
    Webview::load_url(&format!("{BASE_URL}/"))
        .map_err(|e| page_failed("the site's page could not be loaded", e))?;
    let raw = Webview::execute_js(SCRIPT)
        .map_err(|e| page_failed("the site's page could not be read", e))?;
    if raw.is_empty() {
        return Err(KeyError::new(
            ExtractionFailureV1::ScriptFailed,
            ProtectedErrorCode::CandidateInvalid,
            "the web page returned nothing",
        ));
    }
    extract(&raw)
}

fn candidate(extracted: &Extracted) -> std::result::Result<CandidateV1, KeyError> {
    let build_id = extracted
        .build
        .clone()
        .unwrap_or_else(|| "unknown".to_string());
    let order = extracted.build.as_deref().and_then(build_order);
    let candidate = CandidateV1 {
        build_id,
        build_order: order,
        payload_b64: STANDARD.encode(extracted.keys.to_payload()),
    };
    candidate
        .validate()
        .map_err(|_| KeyError::invalid("the key material does not fit the cache"))?;
    Ok(candidate)
}

/// A key set and where it came from.
pub struct Snapshot {
    /// The cache generation, used to reject exactly this publication. `None` for the in-memory copy.
    generation: Option<String>,
    pub keys: Keys,
}

thread_local! {
    static MEMORY: RefCell<Option<Keys>> = const { RefCell::new(None) };
}

fn cache_available() -> bool {
    matches!(
        protected::call(&ProtectedRequestV1::capabilities()),
        Ok(ProtectedValueV1::Capabilities { features }) if features.iter().any(|f| f == DERIVED_CACHE)
    )
}

fn host_error(error: ProtectedError, detail: Option<String>) -> Error {
    let text = match detail {
        Some(detail) => format!("MangaFire's keys could not be read: {detail}"),
        None => format!("MangaFire's keys are unavailable ({:?})", error.code()),
    };
    Error::Host(text)
}

/// Returns the current keys: the shared published set when the host has one, otherwise a copy kept
/// in memory. Reading the keys from the site needs the app in the foreground.
pub fn acquire() -> Result<Snapshot> {
    if !cache_available() {
        if let Some(keys) = MEMORY.with(|m| m.borrow().clone()) {
            return Ok(Snapshot {
                generation: None,
                keys,
            });
        }
        let extracted =
            harvest().map_err(|e| host_error(ProtectedError::new(e.code), Some(e.detail)))?;
        MEMORY.with(|m| *m.borrow_mut() = Some(extracted.keys.clone()));
        return Ok(Snapshot {
            generation: None,
            keys: extracted.keys,
        });
    }
    let mut detail = None;
    let snapshot =
        protected::get_or_refresh_with(&ProtectedRequestV1::acquire(BASE_URL, RESOURCE), || {
            harvest()
                .and_then(|extracted| candidate(&extracted))
                .map_err(|e| {
                    detail = Some(e.detail.clone());
                    (e.reason, ProtectedError::new(e.code))
                })
        })
        .map_err(|error| host_error(error, detail))?;
    let payload = STANDARD
        .decode(&snapshot.payload_b64)
        .ok()
        .and_then(|bytes| Keys::from_payload(&bytes))
        .ok_or_else(|| Error::Host("MangaFire's published keys are unreadable".into()))?;
    Ok(Snapshot {
        generation: Some(snapshot.generation),
        keys: payload,
    })
}

/// Marks `snapshot` as rejected by the server so the next [`acquire`] reads fresh keys.
pub fn reject(snapshot: &Snapshot) {
    match &snapshot.generation {
        Some(generation) => {
            let _ = protected::call(&ProtectedRequestV1::invalidate_rejected(
                BASE_URL,
                RESOURCE,
                generation.clone(),
            ));
        }
        None => MEMORY.with(|m| *m.borrow_mut() = None),
    }
}

#[cfg(test)]
impl Keys {
    /// A synthetic key set for tests in other modules.
    pub fn for_tests() -> Self {
        Self {
            hmac: b"hmac key for tests, 32 bytes!!!!".to_vec(),
            aes: *b"aes key for the tests, 32 bytes!",
            prefix: "tp1".into(),
            seen: 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Synthetic key material: nothing here was ever the site's.
    const HMAC: &[u8] = b"hmac key for tests, 32 bytes!!!!";
    const AES: [u8; 32] = *b"aes key for the tests, 32 bytes!";
    const PREFIX: &str = "tp1";

    /// What the site's client would sign: `path`, the percent-encoded query, and `vrf`.
    fn site_url(key: &[u8], path: &str, params: &[(&str, &str)]) -> String {
        let query = sign::query(params);
        let input = sign::input(path, &query);
        let vrf = sign::vrf(key, PREFIX, "1oq7p", &input).unwrap();
        if query.is_empty() {
            format!("https://mangafire.to{path}?vrf={vrf}")
        } else {
            format!("https://mangafire.to{path}?{query}&vrf={vrf}")
        }
    }

    fn page_result(urls: Vec<String>, keys: Vec<(&str, Vec<u8>)>) -> String {
        json!({
            "k": keys.iter().map(|(a, b)| json!({"a": a, "h": hex_encode(b)})).collect::<Vec<_>>(),
            "u": urls,
            "p": "polyfill-mxtslxy4BAQMlr0d.js",
            "s": [200],
            "e": null,
        })
        .to_string()
    }

    fn typical() -> String {
        page_result(
            vec![
                site_url(HMAC, "/api/v2/filter-options", &[]),
                site_url(
                    HMAC,
                    "/api/v2/titles",
                    &[("keyword", "one piece"), ("limit", "1")],
                ),
            ],
            vec![("AES-GCM", AES.to_vec()), ("HMAC", HMAC.to_vec())],
        )
    }

    #[test]
    fn keys_are_identified_by_reproducing_a_signed_url() {
        let extracted = extract(&typical()).unwrap();
        assert_eq!(extracted.keys.hmac, HMAC);
        assert_eq!(extracted.keys.aes, AES);
        assert_eq!(extracted.keys.prefix, PREFIX);
        assert_eq!(extracted.keys.seen, 2);
        assert_eq!(extracted.build.as_deref(), Some("mxtslxy4"));
    }

    #[test]
    fn signing_reproduces_what_the_site_produced() {
        let keys = extract(&typical()).unwrap().keys;
        let params = [("keyword", "one piece"), ("limit", "1")];
        // The step in `site_url` is the window containing this instant.
        let now = 1_700_000_000;
        assert_eq!(
            keys.signed_url(now, "/titles", &params).unwrap(),
            site_url(HMAC, "/api/v2/titles", &params)
        );
        assert_eq!(
            keys.signed_url(now, "/filter-options", &[] as &[(&str, &str)])
                .unwrap(),
            site_url(HMAC, "/api/v2/filter-options", &[])
        );
    }

    #[test]
    fn a_key_that_does_not_reproduce_any_url_is_refused() {
        let wrong = page_result(
            vec![site_url(HMAC, "/api/v2/titles", &[("limit", "1")])],
            vec![
                ("AES-GCM", AES.to_vec()),
                ("HMAC", b"some other 32 byte key material.".to_vec()),
            ],
        );
        let error = extract(&wrong).unwrap_err();
        assert_eq!(error.reason, ExtractionFailureV1::ModuleUnsupported);
        assert!(
            error.detail.contains("no imported key reproduces"),
            "{}",
            error.detail
        );
        assert!(error.detail.contains("1 signed URLs"));
    }

    #[test]
    fn a_missing_response_key_is_refused_without_leaking_material() {
        let raw = page_result(
            vec![site_url(HMAC, "/api/v2/titles", &[("limit", "1")])],
            vec![("HMAC", HMAC.to_vec())],
        );
        let error = extract(&raw).unwrap_err();
        assert!(error.detail.contains("no response key"));
        assert!(!error.detail.contains(&hex_encode(HMAC)));
        assert!(!error.detail.contains("mangafire.to"));
    }

    #[test]
    fn the_matching_key_is_found_among_decoys() {
        let raw = page_result(
            vec![site_url(HMAC, "/api/v2/titles", &[("limit", "1")])],
            vec![
                ("HMAC", b"a decoy key, also 32 bytes long".to_vec()),
                ("AES-GCM", b"a decoy aes key, 32 bytes long!!".to_vec()),
                ("HMAC", HMAC.to_vec()),
                ("AES-GCM", AES.to_vec()),
            ],
        );
        let extracted = extract(&raw).unwrap();
        assert_eq!(extracted.keys.hmac, HMAC);
        // The last AES key imported is the one the client keeps.
        assert_eq!(extracted.keys.aes, AES);
        assert_eq!(extracted.keys.seen, 4);
    }

    #[test]
    fn unreadable_page_output_is_an_invalid_material_failure() {
        assert_eq!(
            extract("not json").unwrap_err().reason,
            ExtractionFailureV1::InvalidMaterial
        );
        assert!(extract("{}").is_err());
    }

    #[test]
    fn payload_round_trips_and_rejects_corruption() {
        let keys = extract(&typical()).unwrap().keys;
        let restored = Keys::from_payload(keys.to_payload().as_bytes()).unwrap();
        assert_eq!(restored.hmac, keys.hmac);
        assert_eq!(restored.aes, keys.aes);
        assert_eq!(restored.prefix, keys.prefix);
        assert_eq!(restored.seen, keys.seen);
        assert!(Keys::from_payload(b"{}").is_none());
        let mut value: serde_json::Value = serde_json::from_str(&keys.to_payload()).unwrap();
        value["a"] = json!("abcd");
        assert!(Keys::from_payload(value.to_string().as_bytes()).is_none());
        value["a"] = json!(hex_encode(&AES));
        value["p"] = json!("bad prefix!");
        assert!(Keys::from_payload(value.to_string().as_bytes()).is_none());
    }

    #[test]
    fn debug_and_description_hide_material() {
        let keys = extract(&typical()).unwrap().keys;
        assert_eq!(format!("{keys:?}"), "Keys([REDACTED])");
        assert_eq!(
            keys.describe(),
            "2 keys harvested, signed-URL match ok, prefix 3 chars"
        );
        let imported = Imported {
            a: "HMAC".into(),
            h: hex_encode(HMAC),
        };
        assert!(!format!("{imported:?}").contains(&hex_encode(HMAC)));
    }

    #[test]
    fn build_stamp_and_order_follow_the_file_name() {
        assert_eq!(
            build_stamp("polyfill-mxtslxy4BAQMlr0d.js").as_deref(),
            Some("mxtslxy4")
        );
        assert_eq!(build_stamp("main-mxtslxy4BAQMlr0d.js"), None);
        assert_eq!(build_stamp("polyfill-short.js"), None);
        assert_eq!(build_order("0").as_deref(), Some("00"));
        assert_eq!(build_order("z").as_deref(), Some("23"));
        assert_eq!(build_order("10").as_deref(), Some("24"));
        // A later stamp orders after an earlier one.
        let earlier = build_order("mxtslxy4").unwrap();
        let later = build_order("mxv7ojqk").unwrap();
        assert!((earlier.len(), &earlier) < (later.len(), &later));
    }

    #[test]
    fn candidates_fit_the_cache_limits() {
        let extracted = extract(&typical()).unwrap();
        let candidate = candidate(&extracted).unwrap();
        assert_eq!(candidate.build_id, "mxtslxy4");
        assert!(candidate.build_order.is_some());
        let payload = STANDARD.decode(&candidate.payload_b64).unwrap();
        assert!(payload.len() < protected::MAX_PAYLOAD_BYTES);
        assert!(Keys::from_payload(&payload).is_some());
    }

    #[test]
    fn the_page_script_is_an_async_body_that_probes_the_clients_own_request() {
        assert!(SCRIPT.starts_with("//# ito-async\n"));
        assert!(SCRIPT.contains("client.get('/filter-options')"));
    }
}
