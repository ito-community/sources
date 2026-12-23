//! The AES key and IV that open MegaPlay's encrypted `enc` sources.
//!
//! The player keeps them in its own script and has changed them before, so the plugin carries the
//! last known pair and uses it first. When that pair no longer opens a response, the plugin runs the
//! player's current scripts in the host's JavaScript runtime (`js_runtime_v1`, Ito 1.12 and later)
//! and records which key and IV the script's own decrypt function hands to Web Crypto. Nothing is
//! matched by name, since the player's names change. A key is accepted only when it opens the
//! response that asked for it.
//!
//! Accepted material is published through the host's derived-material cache, which shares it
//! between calls. Hosts without that cache keep a copy in memory. The key bytes are never logged or
//! put into error text.
//!
//! This file is the same in the `anikoto` and `hianime` plugins.

use std::cell::RefCell;
use std::fmt;

use aes::cipher::{BlockCipherDecrypt, BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use base64::Engine;
use base64::alphabet;
use base64::engine::general_purpose::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use ito_rs::protected::{
    self, CandidateV1, ExtractionFailureV1, ProtectedError, ProtectedErrorCode, ProtectedRequestV1,
    ProtectedValueV1,
};
use ito_rs::script::{self, Script};

/// The last known key: 16 bytes, zero-padded to 32 by the player.
const KNOWN_KEY: &[u8; 16] = b"i?LMTAx0Q6,:}50U";
const KNOWN_IV: &[u8; 16] = b"W0;27ToaUpl_P%'c";

/// Name of the cached material in the host's derived-material cache.
const RESOURCE: &str = "megaplay.player-key.v1";
const DERIVED_CACHE: &str = "derived_cache_v1";

/// The most player scripts one extraction downloads.
const MAX_SCRIPTS: usize = 12;
/// The largest script handed to the runtime, and the most script text one run takes.
const MAX_SCRIPT_BYTES: usize = 192 * 1024;
const MAX_PROGRAM_BYTES: usize = 400 * 1024;
/// The player's start-up needs a few milliseconds; these bounds only stop a runaway script.
const RUNTIME_CPU_MS: u32 = 4_000;
const RUNTIME_TIMEOUT_MS: u32 = 8_000;

/// Runs the player's scripts as page code and records what they pass to Web Crypto.
///
/// A script that expects page objects (`document`, `jwplayer`, ...) gets an inert stand-in for each
/// one it reports missing, so it reaches the point where it defines its functions and constants.
/// Every function it defines that mentions `importKey` is then called with the response, found by
/// that text and not by name. The program runs without network access.
const PROGRAM: &str = r##"
const ordinary = new Set(Object.getOwnPropertyNames(globalThis));
const standIns = new WeakSet();
const standIn = () => {
  const proxy = new Proxy(function () {}, {
    get: (_, key) => (key === 'then' ? undefined : key === Symbol.toPrimitive ? () => '' : proxy),
    set: () => true,
    has: () => true,
    apply: () => proxy,
    construct: () => proxy,
  });
  standIns.add(proxy);
  return proxy;
};
const bytesOf = (data) => (ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data));
const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
const keys = [];
const ivs = [];
const subtle = SubtleCrypto.prototype;
const importKey = subtle.importKey;
const decrypt = subtle.decrypt;
subtle.importKey = function (format, data, algorithm) {
  try { if (format === 'raw') keys.push({ a: String(algorithm && algorithm.name ? algorithm.name : algorithm), h: hex(bytesOf(data)) }); } catch (e) {}
  return importKey.apply(this, arguments);
};
subtle.decrypt = function (algorithm) {
  try { if (algorithm && algorithm.iv) ivs.push({ a: String(algorithm.name), h: hex(bytesOf(algorithm.iv)) }); } catch (e) {}
  return decrypt.apply(this, arguments);
};
const load = (source) => {
  const missing = new Set();
  for (let attempt = 0; attempt < 40; attempt++) {
    try { (0, eval)(source); return; } catch (e) {
      const name = /([\w$]+)'? is not defined/.exec(String(e && e.message));
      if (!name || missing.has(name[1])) return;
      missing.add(name[1]);
      globalThis[name[1]] = standIn();
    }
  }
};
const probed = new WeakSet();
let called = 0;
let failure = null;
try {
  for (const source of files) {
    load(source);
    for (const name of Object.getOwnPropertyNames(globalThis)) {
      if (ordinary.has(name) || called >= 6) continue;
      let value;
      try { value = globalThis[name]; } catch (e) { continue; }
      if (typeof value !== 'function' || standIns.has(value) || probed.has(value)) continue;
      probed.add(value);
      if (!Function.prototype.toString.call(value).includes('importKey')) continue;
      called++;
      try { await Promise.race([value(enc), new Promise((resolve) => setTimeout(resolve, 1500))]); } catch (e) {}
    }
  }
} catch (e) {
  failure = String(e && e.message).slice(0, 80);
}
subtle.importKey = importKey;
subtle.decrypt = decrypt;
export default JSON.stringify({ k: keys, i: ivs, n: called, e: failure });
"##;

/// An AES-CBC key and IV, as the player hands them to Web Crypto.
#[derive(Clone, PartialEq, Eq)]
pub struct Material {
    key: Vec<u8>,
    iv: [u8; 16],
}

impl fmt::Debug for Material {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Material")
            .field("key", &"[REDACTED]")
            .field("iv", &"[REDACTED]")
            .finish()
    }
}

impl Material {
    /// The last known pair.
    fn known() -> Self {
        let mut key = vec![0u8; 32];
        key[..KNOWN_KEY.len()].copy_from_slice(KNOWN_KEY);
        Self { key, iv: *KNOWN_IV }
    }

    fn new(key: Vec<u8>, iv: &[u8]) -> Option<Self> {
        let iv = <[u8; 16]>::try_from(iv).ok()?;
        matches!(key.len(), 16 | 24 | 32).then_some(Self { key, iv })
    }

    fn to_payload(&self) -> String {
        serde_json::json!({ "k": hex_encode(&self.key), "i": hex_encode(&self.iv) }).to_string()
    }

    fn from_payload(bytes: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let key = hex_decode(value.get("k")?.as_str()?)?;
        let iv = hex_decode(value.get("i")?.as_str()?)?;
        Self::new(key, &iv)
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

/// Opens `enc` and returns the stream file it names. `None` when the material does not open it.
///
/// `enc` is base64 in the standard or URL-safe alphabet, padding optional. The plaintext is the JSON
/// `{"file": ...}`, AES-CBC with PKCS#7 padding.
fn open(enc: &str, material: &Material) -> Option<String> {
    let standard = enc.replace('-', "+").replace('_', "/");
    let engine = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let mut data = engine.decode(standard).ok()?;
    let plain = match material.key.len() {
        16 => open_blocks::<aes::Aes128>(material, &mut data),
        24 => open_blocks::<aes::Aes192>(material, &mut data),
        32 => open_blocks::<aes::Aes256>(material, &mut data),
        _ => None,
    }?;
    let json: serde_json::Value = serde_json::from_slice(plain).ok()?;
    json.get("file")?.as_str().map(str::to_string)
}

fn open_blocks<'a, C>(material: &Material, data: &'a mut [u8]) -> Option<&'a [u8]>
where
    C: BlockCipherDecrypt,
    cbc::Decryptor<C>: KeyIvInit + BlockModeDecrypt,
{
    cbc::Decryptor::<C>::new_from_slices(&material.key, &material.iv)
        .ok()?
        .decrypt_padded::<Pkcs7>(data)
        .ok()
}

/// A player page: its origin and its HTML. The page names the scripts that hold the key.
#[derive(Debug, Clone, Copy)]
pub struct Page<'a> {
    /// `https://host` of the player, without a trailing slash.
    pub origin: &'a str,
    pub html: &'a str,
}

/// Why the key could not be had.
#[derive(Debug)]
pub struct KeyError {
    kind: Kind,
    detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The known key failed and the host cannot run the player's scripts.
    HostTooOld,
    /// The player's scripts could not be found or downloaded.
    Discovery,
    /// The player's scripts ran but failed.
    Script,
    /// The scripts ran, but no key they used opens the response.
    Material,
    /// The host's cache refused or failed.
    Cache,
}

impl KeyError {
    fn new(kind: Kind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    fn failure(&self) -> (ExtractionFailureV1, ProtectedErrorCode) {
        match self.kind {
            Kind::Script => (
                ExtractionFailureV1::ScriptFailed,
                ProtectedErrorCode::CandidateInvalid,
            ),
            Kind::Material => (
                ExtractionFailureV1::InvalidMaterial,
                ProtectedErrorCode::CandidateInvalid,
            ),
            Kind::HostTooOld | Kind::Discovery | Kind::Cache => (
                ExtractionFailureV1::DiscoveryFailed,
                ProtectedErrorCode::CandidateInvalid,
            ),
        }
    }
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            Kind::HostTooOld => write!(
                f,
                "MegaPlay changed the key to its sources, and this version of Ito cannot read the new one; update Ito"
            ),
            _ => write!(
                f,
                "MegaPlay's source key could not be read: {}",
                self.detail
            ),
        }
    }
}

impl std::error::Error for KeyError {}

/// What the key lookup needs from the host. [`Live`] is the real one.
pub trait Host {
    /// Whether the host can run scripts (`js_runtime_v1`).
    fn runtime_available(&self) -> bool;
    /// Downloads scripts together: one entry per URL, `None` for a script that did not load.
    fn fetch_scripts(&self, urls: &[String]) -> Vec<Option<String>>;
    /// Runs an ES module program with `origin` as its location and returns its default export.
    fn run(&self, source: String, origin: &str) -> Result<String, KeyError>;
    /// Returns the published material, calling `refresh` for new material when there is none.
    fn acquire(
        &self,
        refresh: &mut dyn FnMut() -> Result<Material, KeyError>,
    ) -> Result<Acquired, KeyError>;
    /// Marks `rejected` as not opening the server's data, so the next [`Host::acquire`] refreshes.
    fn reject(&self, rejected: &Acquired);
}

/// Published material and the cache generation it came from.
pub struct Acquired {
    material: Material,
    /// `None` for the in-memory copy.
    generation: Option<String>,
}

impl fmt::Debug for Acquired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Acquired")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Returns the stream file named by `enc`.
///
/// The known key goes first. When it does not open `enc`, the published key goes next, and when
/// that fails too the player's current scripts are read once for a new one.
///
/// # Errors
/// Fails when the host cannot run scripts, or when no key the player uses opens `enc`.
pub fn decrypt(host: &impl Host, page: &Page<'_>, enc: &str) -> Result<String, KeyError> {
    if let Some(file) = open(enc, &Material::known()) {
        return Ok(file);
    }
    if !host.runtime_available() {
        return Err(KeyError::new(Kind::HostTooOld, "no script runtime"));
    }
    let mut refresh = || harvest(host, page, enc);
    let published = host.acquire(&mut refresh)?;
    if let Some(file) = open(enc, &published.material) {
        return Ok(file);
    }
    host.reject(&published);
    let refreshed = host.acquire(&mut refresh)?;
    open(enc, &refreshed.material).ok_or_else(|| {
        KeyError::new(
            Kind::Material,
            "the key the player uses does not open its sources",
        )
    })
}

/// The script files `page` names on its own origin, in page order.
fn script_urls(page: &Page<'_>) -> Vec<String> {
    let lower = page.html.to_ascii_lowercase();
    let mut urls: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(found) = lower[from..].find("<script") {
        let start = from + found;
        let end = lower[start..]
            .find('>')
            .map_or(lower.len(), |at| start + at);
        from = end;
        let Some(src) = attribute(&page.html[start..end], "src") else {
            continue;
        };
        let url = if src.starts_with(&format!("{}/", page.origin)) {
            src.to_string()
        } else if src.starts_with('/') && !src.starts_with("//") {
            format!("{}{src}", page.origin)
        } else {
            continue;
        };
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls.truncate(MAX_SCRIPTS);
    urls
}

/// The quoted value of `name` in a start tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let at = from + found;
        from = at + name.len();
        let before = lower[..at].chars().next_back();
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let rest = tag[from..].trim_start().strip_prefix('=')?.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let value = &rest[1..];
        return value.find(quote).map(|close| &value[..close]);
    }
    None
}

/// Reads the player's scripts and returns the key the one that decrypts uses, checked against `enc`.
fn harvest(host: &impl Host, page: &Page<'_>, enc: &str) -> Result<Material, KeyError> {
    let urls = script_urls(page);
    if urls.is_empty() {
        return Err(KeyError::new(
            Kind::Discovery,
            "the player page lists no scripts",
        ));
    }
    let mut total = 0;
    let mut scripts: Vec<String> = Vec::new();
    for text in host.fetch_scripts(&urls).into_iter().flatten() {
        if text.contains("importKey")
            && text.len() <= MAX_SCRIPT_BYTES
            && total + text.len() <= MAX_PROGRAM_BYTES
        {
            total += text.len();
            scripts.push(text);
        }
    }
    if scripts.is_empty() {
        return Err(KeyError::new(
            Kind::Discovery,
            "none of the player's scripts uses Web Crypto",
        ));
    }
    let program = format!(
        "const files = {};\nconst enc = {};\n{PROGRAM}",
        serde_json::Value::from(scripts),
        serde_json::Value::from(enc),
    );
    let output = host.run(program, &format!("{}/", page.origin))?;
    material_from(&output, enc)
}

/// The material in the program's output that opens `enc`.
fn material_from(output: &str, enc: &str) -> Result<Material, KeyError> {
    let unreadable = || {
        KeyError::new(
            Kind::Material,
            "the player's script gave no readable result",
        )
    };
    let seen: serde_json::Value = serde_json::from_str(output).map_err(|_| unreadable())?;
    let entries = |name: &str, lengths: &[usize]| -> Vec<Vec<u8>> {
        seen.get(name)
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter(|entry| entry.get("a").and_then(serde_json::Value::as_str) == Some("AES-CBC"))
            .filter_map(|entry| hex_decode(entry.get("h")?.as_str()?))
            .filter(|bytes| lengths.contains(&bytes.len()))
            .collect()
    };
    let keys = entries("k", &[16, 24, 32]);
    let ivs = entries("i", &[16]);
    if keys.is_empty() || ivs.is_empty() {
        return Err(KeyError::new(
            Kind::Material,
            "the player's scripts did not decrypt with AES-CBC",
        ));
    }
    keys.iter()
        .flat_map(|key| ivs.iter().map(move |iv| (key, iv)))
        .filter_map(|(key, iv)| Material::new(key.clone(), iv))
        .find(|material| open(enc, material).is_some())
        .ok_or_else(|| {
            KeyError::new(
                Kind::Material,
                "no key the player's scripts used opens its sources",
            )
        })
}

thread_local! {
    static MEMORY: RefCell<Option<Material>> = const { RefCell::new(None) };
}

/// The real host: the app's script runtime and derived-material cache.
///
/// `site` is the plugin's own origin: the cache only serves sites a plugin declares. `fetch` loads
/// the player's scripts with the plugin's own request rules.
pub struct Live<F> {
    site: &'static str,
    fetch: F,
}

impl<F: Fn(&[String]) -> Vec<Option<Vec<u8>>>> Live<F> {
    pub fn new(site: &'static str, fetch: F) -> Self {
        Self { site, fetch }
    }

    fn cache_available() -> bool {
        matches!(
            protected::call(&ProtectedRequestV1::capabilities()),
            Ok(ProtectedValueV1::Capabilities { features }) if features.iter().any(|f| f == DERIVED_CACHE)
        )
    }
}

fn cache_error(error: ProtectedError, detail: Option<String>) -> KeyError {
    let detail =
        detail.unwrap_or_else(|| format!("the host's key cache failed ({:?})", error.code()));
    KeyError::new(Kind::Cache, detail)
}

impl<F: Fn(&[String]) -> Vec<Option<Vec<u8>>>> Host for Live<F> {
    fn runtime_available(&self) -> bool {
        script::runtime_available()
    }

    fn fetch_scripts(&self, urls: &[String]) -> Vec<Option<String>> {
        (self.fetch)(urls)
            .into_iter()
            .map(|body| body.and_then(|bytes| String::from_utf8(bytes).ok()))
            .collect()
    }

    fn run(&self, source: String, origin: &str) -> Result<String, KeyError> {
        Script::module(source)
            .origin(origin)
            .cpu_ms(RUNTIME_CPU_MS)
            .timeout_ms(RUNTIME_TIMEOUT_MS)
            .run()
            .map(|output| output.text)
            .map_err(|error| {
                KeyError::new(
                    Kind::Script,
                    format!("the player's script failed ({:?})", error.code()),
                )
            })
    }

    fn acquire(
        &self,
        refresh: &mut dyn FnMut() -> Result<Material, KeyError>,
    ) -> Result<Acquired, KeyError> {
        if !Self::cache_available() {
            if let Some(material) = MEMORY.with(|memory| memory.borrow().clone()) {
                return Ok(Acquired {
                    material,
                    generation: None,
                });
            }
            let material = refresh()?;
            MEMORY.with(|memory| *memory.borrow_mut() = Some(material.clone()));
            return Ok(Acquired {
                material,
                generation: None,
            });
        }
        let mut detail = None;
        let snapshot = protected::get_or_refresh_with(
            &ProtectedRequestV1::acquire(self.site, RESOURCE),
            || {
                let candidate = refresh().and_then(|material| {
                    let candidate = CandidateV1 {
                        build_id: "player".to_string(),
                        build_order: None,
                        payload_b64: STANDARD.encode(material.to_payload()),
                    };
                    candidate.validate().map_err(|_| {
                        KeyError::new(Kind::Material, "the key does not fit the cache")
                    })?;
                    Ok(candidate)
                });
                candidate.map_err(|error| {
                    detail = Some(error.to_string());
                    let (reason, code) = error.failure();
                    (reason, ProtectedError::new(code))
                })
            },
        )
        .map_err(|error| cache_error(error, detail))?;
        let material = STANDARD
            .decode(&snapshot.payload_b64)
            .ok()
            .and_then(|bytes| Material::from_payload(&bytes))
            .ok_or_else(|| KeyError::new(Kind::Cache, "the published key is unreadable"))?;
        Ok(Acquired {
            material,
            generation: Some(snapshot.generation),
        })
    }

    fn reject(&self, rejected: &Acquired) {
        match &rejected.generation {
            Some(generation) => {
                let _ = protected::call(&ProtectedRequestV1::invalidate_rejected(
                    self.site,
                    RESOURCE,
                    generation.clone(),
                ));
            }
            None => MEMORY.with(|memory| *memory.borrow_mut() = None),
        }
    }
}

/// `file` sealed with the known key, for tests in other modules.
#[cfg(test)]
pub fn seal_with_known_key(file: &str) -> String {
    seal(file, &Material::known())
}

/// Encrypts `file` the way the player does, for tests.
#[cfg(test)]
fn seal(file: &str, material: &Material) -> String {
    use aes::cipher::BlockModeEncrypt;
    let plain = serde_json::json!({ "file": file }).to_string();
    let mut buffer = vec![0u8; plain.len() + 16];
    buffer[..plain.len()].copy_from_slice(plain.as_bytes());
    let sealed = cbc::Encryptor::<aes::Aes256>::new_from_slices(&material.key, &material.iv)
        .expect("test material is AES-256")
        .encrypt_padded::<Pkcs7>(&mut buffer, plain.len())
        .expect("buffer has room for the padding block");
    STANDARD.encode(sealed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const ORIGIN: &str = "https://player.example";
    const FILE: &str = "https://cdn.example/master.m3u8";

    fn rotated() -> Material {
        Material::new(vec![7; 32], &[9; 16]).expect("valid test material")
    }

    fn page() -> Page<'static> {
        Page {
            origin: ORIGIN,
            html: r#"<script src="https://player.example/lib/a.js?v=1"></script>"#,
        }
    }

    /// A host with canned scripts and counters for what it was asked to do.
    struct Fake {
        runtime: bool,
        /// What the program returns: the material the player's script "used".
        used: Option<Material>,
        runs: Cell<usize>,
        acquires: Cell<usize>,
        rejects: Cell<usize>,
        published: RefCell<Option<Material>>,
    }

    impl Fake {
        fn new(runtime: bool, used: Option<Material>) -> Self {
            Self {
                runtime,
                used,
                runs: Cell::new(0),
                acquires: Cell::new(0),
                rejects: Cell::new(0),
                published: RefCell::new(None),
            }
        }
    }

    impl Host for Fake {
        fn runtime_available(&self) -> bool {
            self.runtime
        }

        fn fetch_scripts(&self, urls: &[String]) -> Vec<Option<String>> {
            urls.iter()
                .map(|_| Some("subtle.importKey()".to_string()))
                .collect()
        }

        fn run(&self, source: String, origin: &str) -> Result<String, KeyError> {
            self.runs.set(self.runs.get() + 1);
            assert_eq!(origin, "https://player.example/");
            assert!(source.contains("subtle.importKey()"));
            let Some(used) = &self.used else {
                return Err(KeyError::new(
                    Kind::Script,
                    "the player's script failed (Exception)",
                ));
            };
            Ok(serde_json::json!({
                "k": [{ "a": "AES-CBC", "h": hex_encode(&used.key) }],
                "i": [{ "a": "AES-CBC", "h": hex_encode(&used.iv) }],
            })
            .to_string())
        }

        fn acquire(
            &self,
            refresh: &mut dyn FnMut() -> Result<Material, KeyError>,
        ) -> Result<Acquired, KeyError> {
            self.acquires.set(self.acquires.get() + 1);
            let existing = self.published.borrow().clone();
            let material = match existing {
                Some(material) => material,
                None => {
                    let material = refresh()?;
                    *self.published.borrow_mut() = Some(material.clone());
                    material
                }
            };
            Ok(Acquired {
                material,
                generation: Some("g".to_string()),
            })
        }

        fn reject(&self, _: &Acquired) {
            self.rejects.set(self.rejects.get() + 1);
            *self.published.borrow_mut() = None;
        }
    }

    #[test]
    fn the_known_key_opens_a_response_without_touching_the_host() {
        let host = Fake::new(true, None);
        let enc = seal(FILE, &Material::known());
        assert_eq!(decrypt(&host, &page(), &enc).as_deref().ok(), Some(FILE));
        assert_eq!(host.runs.get(), 0);
        assert_eq!(host.acquires.get(), 0);
    }

    #[test]
    fn a_rotated_key_is_read_from_the_players_script_once_and_then_reused() {
        let host = Fake::new(true, Some(rotated()));
        let enc = seal(FILE, &rotated());
        assert_eq!(decrypt(&host, &page(), &enc).as_deref().ok(), Some(FILE));
        assert_eq!(host.runs.get(), 1);
        assert_eq!(decrypt(&host, &page(), &enc).as_deref().ok(), Some(FILE));
        assert_eq!(host.runs.get(), 1, "the published key serves the next call");
        assert_eq!(host.rejects.get(), 0);
    }

    #[test]
    fn a_stale_published_key_is_rejected_and_refreshed_once() {
        let host = Fake::new(true, Some(rotated()));
        *host.published.borrow_mut() =
            Some(Material::new(vec![1; 32], &[2; 16]).expect("material"));
        let enc = seal(FILE, &rotated());
        assert_eq!(decrypt(&host, &page(), &enc).as_deref().ok(), Some(FILE));
        assert_eq!(host.rejects.get(), 1);
        assert_eq!(host.runs.get(), 1);
        assert_eq!(host.acquires.get(), 2);
    }

    #[test]
    fn an_older_host_never_runs_a_script() {
        let host = Fake::new(false, Some(rotated()));
        let enc = seal(FILE, &rotated());
        let error = decrypt(&host, &page(), &enc).expect_err("the known key is stale");
        assert_eq!(host.runs.get(), 0);
        assert_eq!(host.acquires.get(), 0);
        assert!(error.to_string().contains("update Ito"), "{error}");
    }

    #[test]
    fn a_failing_script_is_a_clear_error_and_runs_once() {
        let host = Fake::new(true, None);
        let enc = seal(FILE, &rotated());
        let error = decrypt(&host, &page(), &enc).expect_err("extraction fails");
        assert_eq!(host.runs.get(), 1);
        assert!(
            error.to_string().contains("the player's script failed"),
            "{error}"
        );
    }

    #[test]
    fn a_key_that_does_not_open_the_response_is_refused() {
        let host = Fake::new(
            true,
            Some(Material::new(vec![5; 32], &[6; 16]).expect("material")),
        );
        let enc = seal(FILE, &rotated());
        let error = decrypt(&host, &page(), &enc).expect_err("the script's key is wrong");
        assert_eq!(host.runs.get(), 1);
        assert!(error.to_string().contains("opens its sources"), "{error}");
        assert!(
            host.published.borrow().is_none(),
            "a wrong key is never published"
        );
    }

    #[test]
    fn a_page_without_scripts_is_a_discovery_error() {
        let host = Fake::new(true, Some(rotated()));
        let page = Page {
            origin: ORIGIN,
            html: "<html></html>",
        };
        let enc = seal(FILE, &rotated());
        let error = decrypt(&host, &page, &enc).expect_err("no scripts");
        assert_eq!(host.runs.get(), 0);
        assert!(error.to_string().contains("lists no scripts"), "{error}");
    }

    #[test]
    fn only_same_origin_scripts_are_listed_once_each() {
        let html = concat!(
            r#"<script src="https://player.example/lib/a.js?v=1"></script>"#,
            r#"<SCRIPT defer SRC='/lib/b.js'></SCRIPT>"#,
            r#"<script src="https://cdn.other.example/x.js"></script>"#,
            r#"<script src="//cdn.other.example/y.js"></script>"#,
            r#"<script src="https://player.example/lib/a.js?v=1"></script>"#,
            r#"<script>var inline = 1;</script>"#,
            r#"<script data-src="/lib/not-this.js"></script>"#,
        );
        let urls = script_urls(&Page {
            origin: ORIGIN,
            html,
        });
        assert_eq!(
            urls,
            [
                "https://player.example/lib/a.js?v=1",
                "https://player.example/lib/b.js"
            ]
        );
    }

    #[test]
    fn material_round_trips_and_hides_its_bytes() {
        let material = rotated();
        let again = Material::from_payload(material.to_payload().as_bytes());
        assert_eq!(again.as_ref(), Some(&material));
        assert!(!format!("{material:?}").contains(&hex_encode(&material.key)));
        assert!(Material::from_payload(b"{\"k\":\"zz\",\"i\":\"00\"}").is_none());
    }

    #[test]
    fn keys_of_every_aes_size_open_a_response() {
        for size in [16usize, 24, 32] {
            let material = Material::new(vec![3; size], &[4; 16]).expect("material");
            let plain = serde_json::json!({ "file": FILE }).to_string();
            let mut buffer = vec![0u8; plain.len() + 16];
            buffer[..plain.len()].copy_from_slice(plain.as_bytes());
            let sealed = {
                use aes::cipher::BlockModeEncrypt;
                match size {
                    16 => {
                        cbc::Encryptor::<aes::Aes128>::new_from_slices(&material.key, &material.iv)
                            .expect("key")
                            .encrypt_padded::<Pkcs7>(&mut buffer, plain.len())
                            .expect("room")
                            .to_vec()
                    }
                    24 => {
                        cbc::Encryptor::<aes::Aes192>::new_from_slices(&material.key, &material.iv)
                            .expect("key")
                            .encrypt_padded::<Pkcs7>(&mut buffer, plain.len())
                            .expect("room")
                            .to_vec()
                    }
                    _ => {
                        cbc::Encryptor::<aes::Aes256>::new_from_slices(&material.key, &material.iv)
                            .expect("key")
                            .encrypt_padded::<Pkcs7>(&mut buffer, plain.len())
                            .expect("room")
                            .to_vec()
                    }
                }
            };
            assert_eq!(
                open(&STANDARD.encode(sealed), &material).as_deref(),
                Some(FILE),
                "AES-{}",
                size * 8
            );
        }
    }
}
