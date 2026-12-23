//! Same-origin bootstrap discovery and bounded evaluation of the signing-material module.
//!
//! The site's `secure-{build}-{hash}.js` chunk imports nothing and builds `{kid, material()}` as a
//! top-level value. A trap on the chunk's own registry object captures that value the moment it is
//! stored and aborts evaluation: `script_eval_v1` could not afford the rest of the module.
//!
//! The same program runs in the host's JavaScript runtime (`js_runtime_v1`), without network access,
//! or in the much slower `script_eval_v1` engine of hosts that lack it.

use crate::key;
use crate::transport::{self, Features, Pace};
use crate::{BASE_URL, HOME_URL};
use ito_rs::html::Node;
use ito_rs::net::{NetResponse, Request};
use ito_rs::net_v3::{AllowanceV3, FetchKindV3, NetFailureV3, NetResponseV3};
use ito_rs::protected::ProtectedErrorCode;
use ito_rs::protected::{CandidateV1, ExtractionFailureV1};
use ito_rs::script::{self, Script, ScriptError, ScriptErrorCode};
use ress::Scanner;
use std::collections::BTreeSet;
use url::Url;

pub(crate) struct ExtractError {
    pub(crate) reason: ExtractionFailureV1,
    pub(crate) code: ProtectedErrorCode,
    /// The engine's own failure code when the module script failed.
    pub(crate) script: Option<ScriptErrorCode>,
}

impl From<ExtractionFailureV1> for ExtractError {
    fn from(reason: ExtractionFailureV1) -> Self {
        Self {
            reason,
            code: ProtectedErrorCode::CandidateInvalid,
            script: None,
        }
    }
}

type ExtractionResult<T> = std::result::Result<T, ExtractionFailureV1>;
const SOURCE_LIMIT: usize = 512 * 1024;

pub(crate) fn approved(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == BASE_URL.strip_prefix("https://")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn resolve(base: &Url, reference: &str) -> ExtractionResult<Url> {
    let url = base
        .join(reference)
        .map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
    if !approved(&url) {
        return Err(ExtractionFailureV1::DiscoveryFailed);
    }
    Ok(url)
}

fn asset_build(url: &Url, prefix: &str) -> Option<String> {
    let name = url.path_segments()?.next_back()?;
    let suffix = name.strip_prefix(prefix)?.strip_suffix(".js")?;
    let (build, hash) = suffix.split_once('-')?;
    if build.is_empty()
        || !build.bytes().all(|b| b.is_ascii_alphanumeric())
        || hash.is_empty()
        || !hash
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return None;
    }
    key::build_order(build)?;
    Some(build.into())
}

/// The distinct same-origin `{prefix}{build}-{hash}.js` assets among `references`. With `build`
/// set, assets of any other build are not candidates.
fn assets(
    base: &Url,
    references: impl IntoIterator<Item = String>,
    prefix: &str,
    build: Option<&str>,
) -> ExtractionResult<BTreeSet<String>> {
    let mut candidates = BTreeSet::new();
    for reference in references {
        // Unrelated scripts and string literals are not signing-module candidates.
        if !reference
            .split('/')
            .next_back()
            .unwrap_or_default()
            .starts_with(prefix)
        {
            continue;
        }
        let resolved = resolve(base, &reference)?;
        if let Some(found) = asset_build(&resolved, prefix)
            && build.is_none_or(|build| build == found)
        {
            candidates.insert(resolved.to_string());
        }
    }
    Ok(candidates)
}

fn single(mut candidates: BTreeSet<String>) -> ExtractionResult<Url> {
    match (candidates.pop_first(), candidates.is_empty()) {
        (Some(only), true) => {
            Url::parse(&only).map_err(|_| ExtractionFailureV1::DiscoveryFailed)
        }
        _ => Err(ExtractionFailureV1::DiscoveryFailed),
    }
}

struct Token<'a> {
    text: &'a str,
    start: usize,
    end: usize,
    string: bool,
    identifier: bool,
    module_keyword: bool,
}

fn tokens(source: &str) -> ExtractionResult<Vec<Token<'_>>> {
    if source.len() > SOURCE_LIMIT {
        return Err(ExtractionFailureV1::ModuleUnsupported);
    }
    Scanner::new(source)
        .filter_map(|item| match item {
            Ok(item) if item.token.is_comment() || item.token.is_eof() => None,
            Ok(item) => Some(Ok(Token {
                text: &source[item.span.start..item.span.end],
                start: item.span.start,
                end: item.span.end,
                string: item.token.is_string(),
                identifier: item.token.is_ident(),
                module_keyword: item.token.matches_keyword_str("import")
                    || item.token.matches_keyword_str("export"),
            })),
            Err(_) => Some(Err(ExtractionFailureV1::ModuleUnsupported)),
        })
        .collect()
}

fn string_value(token: &Token<'_>) -> ExtractionResult<String> {
    if !token.string || token.text.len() < 2 {
        return Err(ExtractionFailureV1::ModuleUnsupported);
    }
    let value = &token.text[1..token.text.len() - 1];
    // Asset specifiers require no escape decoding. Reject instead of guessing escaped paths.
    if value.contains(['\\', '\n', '\r']) {
        return Err(ExtractionFailureV1::ModuleUnsupported);
    }
    Ok(value.into())
}

/// The one asset of the given `prefix` and `build` that a module source names in a string.
fn module_url(base: &Url, source: &str, prefix: &str, build: &str) -> ExtractionResult<Url> {
    let references = tokens(source)?
        .iter()
        .filter(|t| t.string && t.text.contains(prefix))
        .map(string_value)
        .collect::<ExtractionResult<Vec<_>>>()?;
    single(assets(base, references, prefix, Some(build))?)
}

/// The span of the registry object's literal: the first `{"__proto__":null}` the chunk assigns. The
/// chunk stores `{kid, material}` on that object. Builds differ in its name and in whether it is
/// shared through the global object, so only the literal is relied on. Later ones are prototypes.
fn registry_literal(tokens: &[Token<'_>]) -> ExtractionResult<(usize, usize)> {
    tokens
        .windows(6)
        .find(|window| {
            window[0].text == "="
                && window[1].text == "{"
                && window[2].string
                && string_value(&window[2]).is_ok_and(|name| name == "__proto__")
                && window[3].text == ":"
                && window[4].text == "null"
                && window[5].text == "}"
        })
        .map(|window| (window[1].start, window[5].end))
        .ok_or(ExtractionFailureV1::ModuleUnsupported)
}

/// Adapt the chunk for the engine: drop its single local export list, run it as a strict script
/// under a trap that captures the signing value, and report that value as JSON.
fn program(source: &str) -> ExtractionResult<String> {
    let tokens = tokens(source)?;
    let unsupported = || ExtractionFailureV1::ModuleUnsupported;
    if tokens
        .iter()
        .any(|t| t.identifier && t.text.starts_with("__ito_"))
    {
        return Err(unsupported());
    }
    let registry = registry_literal(&tokens)?;
    let mut export = None;
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        if !token.module_keyword {
            i += 1;
            continue;
        }
        // Only one `export{…};` is supported. Imports mean the chunk is not self-contained.
        if token.text != "export" || export.is_some() {
            return Err(unsupported());
        }
        let start = token.start;
        i += 1;
        if tokens.get(i).map(|t| t.text) != Some("{") {
            return Err(unsupported());
        }
        i += 1;
        while tokens.get(i).map(|t| t.text) != Some("}") {
            let token = tokens.get(i).ok_or_else(unsupported)?;
            if !(token.identifier || token.text == ",") {
                return Err(unsupported());
            }
            i += 1;
        }
        let mut end = tokens[i].end;
        i += 1;
        match tokens.get(i) {
            Some(t) if t.text == "from" => return Err(unsupported()),
            Some(t) if t.text == ";" => {
                end = t.end;
                i += 1;
            }
            _ => {}
        }
        export = Some((start, end));
    }
    let (before, after) = match export {
        Some((start, end)) => (&source[..start], &source[end..]),
        None => (source, ""),
    };
    if registry.1 > before.len() {
        return Err(unsupported());
    }
    let (head, literal, tail) = (
        &before[..registry.0],
        &before[registry.0..registry.1],
        &before[registry.1..],
    );
    let out = format!("{PRELUDE}try{{\n{head}__ito_trap({literal}){tail}{after}\n}}catch(e){{if(e!==__ito_stop)throw e;}}\n{REPORT}");
    if out.len() > SOURCE_LIMIT {
        return Err(unsupported());
    }
    Ok(out)
}

// The chunk's start-up refuses an environment that is not a browser: it reads
// `navigator.appCodeName` and fails unless it is "Mozilla". `script_eval_v1` has no `navigator`, and
// the other engine's cannot be replaced. The chunk needs nothing else to derive the key material,
// so no other browser object is provided. `program` wraps the registry object in
// `__ito_trap`. The chunk's `registry.<name> = {kid, material}` store is the first object of that
// shape, which the trap keeps before throwing a private sentinel to stop the evaluation: the
// remainder of the chunk would otherwise exceed the fuel of `script_eval_v1`.
const PRELUDE: &str = r#""use strict";
if(typeof navigator==='undefined')globalThis.navigator={appCodeName:'Mozilla'};else Object.defineProperty(navigator,'appCodeName',{value:'Mozilla'});
const __ito_stop={};let __ito_cap=null;
const __ito_trap=o=>new Proxy(o,{set(t,p,v,r){if(v&&typeof v==='object'&&typeof v.kid==='string'&&typeof v.material==='function'){__ito_cap=v;throw __ito_stop;}return Reflect.set(t,p,v,r);}});
"#;
// `null` is reported for anything but a 1088-byte value; `key::candidate` rejects it.
const REPORT: &str = r#"(()=>{if(!__ito_cap)return 'null';const raw=__ito_cap.material();if(!raw||raw.length!==1088)return 'null';const material=Array.from(raw);if(!material.every(n=>Number.isInteger(n)&&n>=0&&n<=255))return 'null';return JSON.stringify({kid:__ito_cap.kid,material});})();
"#;

const MAX_OUTPUT_BYTES: u32 = 65_536;

fn evaluate(source: &str, js_runtime: bool) -> std::result::Result<String, ScriptError> {
    if js_runtime {
        Script::script(source)
            .origin(format!("{BASE_URL}/"))
            .max_output_bytes(MAX_OUTPUT_BYTES)
            .run()
            .map(|output| output.text)
    } else {
        script::evaluate(source, script::MAX_TIMEOUT_MS, MAX_OUTPUT_BYTES)
    }
}

pub(crate) fn extract(
    budget: &mut ApiBudget,
    features: Features,
) -> std::result::Result<CandidateV1, ExtractError> {
    extract_with(
        |url| fetch(url, budget, features),
        |body| {
            let document = Node::new(body);
            let mut references = Vec::new();
            for (selector, attribute) in [
                ("script[src]", "src"),
                ("link[rel=modulepreload]", "href"),
            ] {
                let nodes = document
                    .select(selector)
                    .map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
                for node in nodes {
                    if let Some(reference) = node
                        .attr(attribute)
                        .map_err(|_| ExtractionFailureV1::DiscoveryFailed)?
                    {
                        references.push(reference);
                    }
                }
            }
            Ok(references)
        },
        |source| evaluate(source, features.js_runtime),
    )
}

/// Fetches one module and checks that the final location is still an approved asset of `build`.
fn fetch_module(
    fetch: &mut impl FnMut(&str) -> std::result::Result<NetResponseV3, ExtractError>,
    url: &Url,
    prefix: &str,
    build: &str,
) -> std::result::Result<(Url, String), ExtractError> {
    let response = fetch(url.as_str())?;
    let final_url =
        Url::parse(&response.final_url).map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
    if !approved(&final_url) || asset_build(&final_url, prefix).as_deref() != Some(build) {
        return Err(ExtractionFailureV1::DiscoveryFailed.into());
    }
    let source =
        String::from_utf8(response.body).map_err(|_| ExtractionFailureV1::ModuleUnsupported)?;
    Ok((final_url, source))
}

fn extract_with(
    mut fetch: impl FnMut(&str) -> std::result::Result<NetResponseV3, ExtractError>,
    mut references: impl FnMut(&[u8]) -> ExtractionResult<Vec<String>>,
    mut evaluate: impl FnMut(&str) -> std::result::Result<String, ScriptError>,
) -> std::result::Result<CandidateV1, ExtractError> {
    let document = fetch(HOME_URL)?;
    let base = Url::parse(&document.final_url).map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
    if !approved(&base) {
        return Err(ExtractionFailureV1::DiscoveryFailed.into());
    }
    let references = references(&document.body)?;
    let main = single(assets(&base, references.iter().cloned(), "main-", None)?)?;
    let build = asset_build(&main, "main-").ok_or(ExtractionFailureV1::DiscoveryFailed)?;
    let mut secure = assets(&base, references, "secure-", Some(&build))?;
    if secure.is_empty() {
        // The document does not preload the chunk: follow main to the api core, which imports it.
        let (main_url, source) = fetch_module(&mut fetch, &main, "main-", &build)?;
        let api = module_url(&main_url, &source, "apicore-", &build)?;
        let (api_url, source) = fetch_module(&mut fetch, &api, "apicore-", &build)?;
        secure.insert(module_url(&api_url, &source, "secure-", &build)?.into());
    }
    let secure = single(secure)?;
    let (_, source) = fetch_module(&mut fetch, &secure, "secure-", &build)?;
    let adapted = program(&source)?;
    let text = evaluate(&adapted).map_err(|error| {
        let code = match error.code() {
            ScriptErrorCode::Cancelled => ProtectedErrorCode::Cancelled,
            ScriptErrorCode::DeadlineExceeded | ScriptErrorCode::CpuLimit => {
                ProtectedErrorCode::DeadlineExceeded
            }
            ScriptErrorCode::CapacityExceeded => ProtectedErrorCode::CapacityExceeded,
            ScriptErrorCode::MissingContext => ProtectedErrorCode::MissingContext,
            ScriptErrorCode::StaleContext => ProtectedErrorCode::StaleContext,
            ScriptErrorCode::CapabilityUnavailable => ProtectedErrorCode::CapabilityUnavailable,
            _ => ProtectedErrorCode::CandidateInvalid,
        };
        ExtractError {
            reason: ExtractionFailureV1::ScriptFailed,
            code,
            script: Some(error.code()),
        }
    })?;
    key::candidate(build, &text).map_err(Into::into)
}

fn fetch(
    url: &str,
    budget: &mut ApiBudget,
    features: Features,
) -> std::result::Result<NetResponseV3, ExtractError> {
    let mut request = Request::get(url);
    request
        .header("Accept", "*/*")
        .header("Referer", HOME_URL);
    let response = budget
        .send_raw(
            &request,
            features,
            if url.ends_with("/home") {
                FetchKindV3::Document
            } else {
                FetchKindV3::Script
            },
            AllowanceV3 {
                transmissions: 4,
                rate_limit_retries: 0,
                challenge_recoveries: 0,
            },
            Pace::for_url(url),
        )
        .map_err(|_| ExtractError::from(ExtractionFailureV1::TransportFailed))?;
    if let Some(failure) = response.failure {
        let code = match failure {
            NetFailureV3::Cancelled => ProtectedErrorCode::Cancelled,
            NetFailureV3::TimedOut | NetFailureV3::QueueDeadline => {
                ProtectedErrorCode::DeadlineExceeded
            }
            NetFailureV3::AdmissionRefused | NetFailureV3::ForegroundRequired => {
                ProtectedErrorCode::StaleContext
            }
            _ => ProtectedErrorCode::CandidateInvalid,
        };
        return Err(ExtractError {
            reason: ExtractionFailureV1::TransportFailed,
            code,
            script: None,
        });
    }
    if !(200..300).contains(&response.status) {
        return Err(ExtractionFailureV1::TransportFailed.into());
    }
    if response.body.len() > SOURCE_LIMIT {
        return Err(ExtractionFailureV1::ModuleUnsupported.into());
    }
    Ok(response)
}

/// One allowance survives the plugin-level signature refresh; host retries consume it too.
pub(crate) struct ApiBudget {
    remaining: AllowanceV3,
}

impl ApiBudget {
    pub(crate) fn new() -> Self {
        Self {
            remaining: AllowanceV3 {
                transmissions: 6,
                rate_limit_retries: 2,
                challenge_recoveries: 1,
            },
        }
    }
    pub(crate) fn ensure_remaining(&self) -> ito_rs::Result<()> {
        if self.remaining.transmissions == 0 {
            Err(ito_rs::Error::Net("Comix request budget exhausted.".into()))
        } else {
            Ok(())
        }
    }

    pub(crate) fn fetch(
        &mut self,
        url: &str,
        features: Features,
        pace: Pace,
    ) -> ito_rs::Result<NetResponse> {
        if self.remaining.transmissions == 0 {
            return Err(ito_rs::Error::Net("Comix request budget exhausted.".into()));
        }
        let mut request = Request::get(url);
        request
            .header("Accept", "application/json")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("X-Rt", "0")
            .header("Referer", HOME_URL);
        self.send(&request, features, FetchKindV3::Xhr, self.remaining, pace)
    }

    pub(crate) fn send(
        &mut self,
        request: &Request,
        features: Features,
        kind: FetchKindV3,
        allowance: AllowanceV3,
        pace: Pace,
    ) -> ito_rs::Result<NetResponse> {
        let response = self.send_raw(request, features, kind, allowance, pace)?;
        transport::checked(response)
    }

    fn send_raw(
        &mut self,
        request: &Request,
        features: Features,
        kind: FetchKindV3,
        allowance: AllowanceV3,
        pace: Pace,
    ) -> ito_rs::Result<NetResponseV3> {
        self.send_with(allowance, |allowance| {
            request.send_profiled(transport::policy(features, kind, allowance, pace))
        })
    }

    pub(crate) fn send_with(
        &mut self,
        allowance: AllowanceV3,
        send: impl FnOnce(AllowanceV3) -> ito_rs::Result<NetResponseV3>,
    ) -> ito_rs::Result<NetResponseV3> {
        self.ensure_remaining()?;
        let allowance = AllowanceV3 {
            transmissions: allowance.transmissions.min(self.remaining.transmissions),
            rate_limit_retries: allowance
                .rate_limit_retries
                .min(self.remaining.rate_limit_retries),
            challenge_recoveries: allowance
                .challenge_recoveries
                .min(self.remaining.challenge_recoveries),
        };
        let response = send(allowance)?;
        self.consume(&response)?;
        Ok(response)
    }

    fn consume(&mut self, response: &NetResponseV3) -> ito_rs::Result<()> {
        let meta = response.meta;
        if meta.transmissions > self.remaining.transmissions
            || meta.rate_limit_retries_used > self.remaining.rate_limit_retries
            || meta.challenge_recoveries_used > self.remaining.challenge_recoveries
            || (response.failure.is_none() && meta.transmissions == 0)
        {
            return Err(ito_rs::Error::Net(
                "Comix response budget metadata invalid.".into(),
            ));
        }
        self.remaining.transmissions -= meta.transmissions;
        self.remaining.rate_limit_retries -= meta.rate_limit_retries_used;
        self.remaining.challenge_recoveries -= meta.challenge_recoveries_used;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::script::ScriptError;

    fn base() -> Url {
        Url::parse("https://comix.li/assets/dist/main-a-h.js").expect("fixture URL")
    }

    /// A synthetic chunk shaped like the real one: a registry initializer, a `{kid, material}`
    /// store into it, and one trailing export list. This registry is shared through the global object.
    const SECURE: &str = "const vmgg=globalThis,vmreg=vmgg.vmreg||(vmgg.vmreg={\"__proto__\":null});\nvar signer={\"kid\":\"synthetic\",\"material\":()=>new Uint8Array(1088).fill(7)};vmreg.s=signer;\nexport{signer as S};\n";

    const MATERIAL: &str = r#"{"kid":"fresh","material":[7]}"#;

    fn material_json(length: usize) -> String {
        serde_json::json!({"kid":"fresh","material":vec![7;length]}).to_string()
    }

    #[test]
    fn assets_are_same_origin_and_resolved_duplicates_are_one_candidate() {
        let found = assets(
            &base(),
            ["secure-a-h.js".into(), "./secure-a-h.js".into(), "main-a-h.js".into()],
            "secure-",
            None,
        )
        .expect("same resolved module");
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            ["https://comix.li/assets/dist/secure-a-h.js"]
        );
        assert_eq!(
            assets(&base(), ["secure-a-h.js?v=1".into(), "./secure-a-h.js?v=2".into()], "secure-", None)
                .expect("queries are distinct")
                .len(),
            2
        );
        for hostile in [
            "https://evil.test/secure-a-h.js",
            "https://comix.to/secure-a-h.js",
            "http://comix.li/secure-a-h.js",
            "https://user@comix.li/secure-a-h.js",
        ] {
            assert!(assets(&base(), [hostile.into()], "secure-", None).is_err());
        }
    }

    #[test]
    fn other_builds_and_malformed_names_are_not_candidates() {
        let refs = || -> Vec<String> {
            ["secure-b-h.js", "secure-a.js", "secure-a-h", "secure--h.js", "secure-a-.js"]
                .map(String::from)
                .into()
        };
        assert!(assets(&base(), refs(), "secure-", Some("a")).expect("ignored").is_empty());
        assert_eq!(
            assets(&base(), refs(), "secure-", None).expect("any build").len(),
            1
        );
        assert!(single(BTreeSet::new()).is_err());
        assert!(single(BTreeSet::from(["https://comix.li/a".into(), "https://comix.li/b".into()])).is_err());
    }

    #[test]
    fn module_references_come_from_strings_only() {
        let url = module_url(
            &base(),
            r#"/* "secure-a-x.js" */ const v='export{n}';import{r as V}from"./secure-a-h.js";"#,
            "secure-",
            "a",
        )
        .expect("one import");
        assert_eq!(url.as_str(), "https://comix.li/assets/dist/secure-a-h.js");
        assert!(module_url(&base(), "'secure-a-h.js';'secure-a-other.js'", "secure-", "a").is_err());
        assert!(module_url(&base(), "'secure-b-h.js'", "secure-", "a").is_err());
        assert!(module_url(&base(), r"'secure-a-\u0068.js'", "secure-", "a").is_err());
    }

    #[test]
    fn program_stops_at_the_trap_and_reports_only_validated_material() {
        let adapted = program(SECURE).expect("supported chunk");
        // The environment and trap come before any chunk code, and the chunk runs under the catch.
        let prelude = adapted.find("globalThis.navigator={appCodeName:'Mozilla'};else").expect("navigator");
        let trap = adapted.find("const __ito_trap=o=>new Proxy(o,").expect("registry trap");
        let body = adapted.find("const vmgg=globalThis").expect("chunk body");
        let catch = adapted.find("}catch(e){if(e!==__ito_stop)throw e;}").expect("sentinel catch");
        let report = adapted.find("raw.length!==1088").expect("length check");
        assert!(adapted.starts_with("\"use strict\";\n"));
        assert!(prelude < trap && trap < body && body < catch && catch < report);
        assert!(adapted[trap..body].contains("typeof v.kid==='string'&&typeof v.material==='function'"));
        assert!(adapted[trap..body].contains("throw __ito_stop"));
        assert!(adapted[report..].contains("n>=0&&n<=255"));
        assert!(adapted.ends_with("JSON.stringify({kid:__ito_cap.kid,material});})();\n"));
        assert!(adapted[body..].contains("(vmgg.vmreg=__ito_trap({\"__proto__\":null}));"));
        assert!(adapted.contains("var signer=") && adapted.contains("vmreg.s=signer;"));
        assert!(!adapted.contains("export{"), "the export list cannot run in a script");
        assert!(adapted.len() <= SOURCE_LIMIT);
    }

    #[test]
    fn token_aware_adaptation_preserves_literals_comments_regex_and_templates() {
        let source = r#"const c='={"__proto__":null}',r1={"__proto__":null};const s='export{x};';const r=/import\{x\}/;const t=`export{x}`;/* export{x}; */export{s as z};"#;
        let adapted = program(source).expect("supported chunk");
        assert!(adapted.contains("const s='export{x};'"));
        assert!(adapted.contains("/import\\{x\\}/"));
        assert!(adapted.contains("`export{x}`"));
        assert!(adapted.contains("/* export{x}; */"));
        assert!(!adapted.contains("export{s as z}"));
        assert!(adapted.contains(r#"const c='={"__proto__":null}',r1=__ito_trap({"__proto__":null});"#));
    }

    #[test]
    fn only_the_first_null_prototype_object_of_a_local_registry_is_trapped() {
        let source = r#"const g=globalThis,r1={"__proto__":null},s={"a":void 0};K.prototype={"__proto__":null};r1.s=s;export{s as t};"#;
        let adapted = program(source).expect("a registry that is not on the global object");
        assert!(adapted.contains(r#"r1=__ito_trap({"__proto__":null}),s="#));
        assert!(adapted.contains(r#"K.prototype={"__proto__":null};"#));
    }

    #[test]
    fn a_chunk_without_an_export_list_is_otherwise_unchanged() {
        let source = r#"var a=1,r1={"__proto__":null};//end"#;
        let adapted = program(source).expect("export lists are optional");
        assert!(adapted.contains("try{\nvar a=1,r1=__ito_trap({\"__proto__\":null});//end\n}catch"));
    }

    #[test]
    fn changed_chunk_forms_fail_closed() {
        let registry = r#"const r1={"__proto__":null};"#;
        let reject = |tail: &str| {
            assert!(
                matches!(program(&format!("{registry}{tail}")), Err(ExtractionFailureV1::ModuleUnsupported)),
                "{tail}"
            );
        };
        reject("export default 1;");
        reject("export const x=1;");
        reject("export{a};export{b};");
        reject("export{a}from'./other.js';");
        reject("export{a(b)};");
        reject("import x from'./a-h.js';");
        reject("import{n as x}from'./a-h.js';export{x};");
        reject("const x=import('./a-h.js');");
        reject("const __ito_stop=1;");
        assert!(program("export{a};").is_err(), "no registry");
        assert!(program("const a={},b={\"__proto__\":x};").is_err(), "no null-prototype object");
        assert!(program("export{a};const a={\"__proto__\":null};").is_err(), "registry after the exports");
        assert!(program(&format!("{registry}/*{}*/", "x".repeat(SOURCE_LIMIT))).is_err());
    }

    fn response_for(url: &str, body: &str) -> NetResponseV3 {
        fixture_response(url, body)
    }

    /// Drives extraction over scripted replies, recording each requested URL.
    fn run(
        references: &[&str],
        replies: &[(&str, &str)],
        evaluate: impl FnMut(&str) -> std::result::Result<String, ScriptError>,
    ) -> (std::result::Result<CandidateV1, ExtractError>, Vec<String>) {
        let mut replies = std::collections::VecDeque::from(
            replies
                .iter()
                .map(|(url, body)| response_for(url, body))
                .collect::<Vec<_>>(),
        );
        let mut requested = Vec::new();
        let result = extract_with(
            |url| {
                requested.push(url.to_owned());
                Ok(replies.pop_front().expect("scripted reply"))
            },
            |_| Ok(references.iter().map(|r| (*r).to_owned()).collect()),
            evaluate,
        );
        (result, requested)
    }

    const HOME: (&str, &str) = ("https://comix.li/home", "");
    const MAIN: &str = "/assets/dist/main-a-h.js";
    const PRELOAD: &str = "/assets/dist/secure-a-h2.js";
    const SECURE_URL: &str = "https://comix.li/assets/dist/secure-a-h2.js";

    #[test]
    fn the_preloaded_secure_chunk_is_fetched_and_evaluated_in_two_requests() {
        let mut evaluated = None;
        let (result, requested) = run(
            &[MAIN, PRELOAD, "/assets/dist/apicore-a-h3.js"],
            &[HOME, (SECURE_URL, SECURE)],
            |source| {
                evaluated = Some(source.to_owned());
                Ok(material_json(1088))
            },
        );
        let candidate = result.unwrap_or_else(|_| panic!("supported extraction"));
        assert_eq!(requested, [HOME_URL, SECURE_URL]);
        assert_eq!(candidate.build_id, "a");
        assert_eq!(evaluated, Some(program(SECURE).expect("program")));
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&candidate.payload_b64)
            .expect("canonical payload");
        assert_eq!(key::SigningKey::parse(&bytes).expect("validated").kid, "fresh");
    }

    #[test]
    fn extraction_follows_the_actual_response_locations() {
        let mut calls = Vec::new();
        let mut replies = std::collections::VecDeque::from([
            response_for("https://comix.li/landing/home", ""),
            response_for("https://comix.li/actual/secure-a-h2.js", SECURE),
        ]);
        let result = extract_with(
            |url| {
                calls.push(url.to_owned());
                Ok(replies.pop_front().expect("two requests"))
            },
            |_| Ok(vec!["assets/main-a-h.js".into(), "assets/secure-a-h2.js".into()]),
            |_| Ok(material_json(1088)),
        );
        assert!(result.is_ok());
        assert_eq!(calls[1], "https://comix.li/landing/assets/secure-a-h2.js");
    }

    #[test]
    fn a_missing_preload_is_found_through_main_and_the_api_core() {
        let (result, requested) = run(
            &[MAIN],
            &[
                HOME,
                ("https://comix.li/assets/dist/main-a-h.js", "const m=['./apicore-a-h3.js','./other-a-h.js'];"),
                (
                    "https://comix.li/assets/dist/apicore-a-h3.js",
                    r#"import{_ as f}from"./vendor-a-h.js";import{r as V}from"./secure-a-h2.js";"#,
                ),
                (SECURE_URL, SECURE),
            ],
            |_| Ok(material_json(1088)),
        );
        assert!(result.is_ok());
        assert_eq!(
            requested,
            [
                HOME_URL,
                "https://comix.li/assets/dist/main-a-h.js",
                "https://comix.li/assets/dist/apicore-a-h3.js",
                SECURE_URL
            ]
        );
    }

    #[test]
    fn hostile_ambiguous_or_foreign_build_secure_references_stop_discovery() {
        let unreachable = |_: &str| -> std::result::Result<String, ScriptError> { panic!("not evaluated") };
        for references in [
            vec![MAIN, "https://evil.test/assets/dist/secure-a-h2.js"],
            vec![MAIN, "https://comix.to/assets/dist/secure-a-h2.js"],
            vec![MAIN, PRELOAD, "/assets/dist/secure-a-h4.js"],
            vec!["/assets/dist/secure-a-h2.js"],
        ] {
            let (result, requested) = run(&references, &[HOME], unreachable);
            assert!(
                matches!(result, Err(ExtractError { reason: ExtractionFailureV1::DiscoveryFailed, .. })),
                "{references:?}"
            );
            assert_eq!(requested, [HOME_URL]);
        }
        // A chunk of another build is not a candidate, so discovery falls back to main and finds nothing.
        let (result, requested) = run(
            &[MAIN, "/assets/dist/secure-b-h2.js"],
            &[HOME, ("https://comix.li/assets/dist/main-a-h.js", "'./apicore-a-h3.js'"), ("https://comix.li/assets/dist/apicore-a-h3.js", "'./secure-b-h2.js'")],
            unreachable,
        );
        assert!(matches!(
            result,
            Err(ExtractError { reason: ExtractionFailureV1::DiscoveryFailed, .. })
        ));
        assert_eq!(requested.len(), 3);
    }

    #[test]
    fn a_secure_response_from_another_place_or_build_is_refused_before_evaluation() {
        for final_url in [
            "https://evil.test/assets/dist/secure-a-h2.js",
            "https://comix.li/assets/dist/secure-b-h2.js",
            "https://comix.li/assets/dist/other-a-h2.js",
            "",
        ] {
            let (result, _) = run(
                &[MAIN, PRELOAD],
                &[HOME, (final_url, SECURE)],
                |_| panic!("not evaluated"),
            );
            assert!(
                matches!(result, Err(ExtractError { reason: ExtractionFailureV1::DiscoveryFailed, .. })),
                "{final_url}"
            );
        }
        let (result, _) = run(&[MAIN, PRELOAD], &[HOME, (SECURE_URL, "import x from'./a.js';")], |_| {
            panic!("not evaluated")
        });
        assert!(matches!(
            result,
            Err(ExtractError { reason: ExtractionFailureV1::ModuleUnsupported, .. })
        ));
    }

    #[test]
    fn changed_origin_missing_url_and_transport_failure_stop_before_evaluation() {
        for final_url in [
            "",
            "https://evil.test/home",
            "https://user:pass@comix.li/home",
            "https://comix.to/home",
            "https://comix.st/home",
            "https://comix.ws/home",
        ] {
            let result = extract_with(
                |_| Ok(fixture_response(final_url, "")),
                |_| panic!("unapproved document"),
                |_| panic!("unapproved script"),
            );
            assert!(matches!(
                result,
                Err(ExtractError { reason: ExtractionFailureV1::DiscoveryFailed, .. })
            ));
        }
        let result = extract_with(
            |_| {
                Err(ExtractError {
                    reason: ExtractionFailureV1::TransportFailed,
                    code: ProtectedErrorCode::Cancelled,
                    script: None,
                })
            },
            |_| panic!("transport cancelled"),
            |_| panic!("transport cancelled"),
        );
        assert!(matches!(
            result,
            Err(ExtractError { code: ProtectedErrorCode::Cancelled, .. })
        ));
    }

    fn extract_fixture(
        result: std::result::Result<String, ScriptError>,
    ) -> std::result::Result<CandidateV1, ExtractError> {
        run(&[MAIN, PRELOAD], &[HOME, (SECURE_URL, SECURE)], |_| result.clone()).0
    }

    #[test]
    fn missing_wrong_sized_or_out_of_range_material_is_invalid() {
        let mut oversized = serde_json::json!({"kid":"a","material":vec![0;1088]});
        oversized["material"][1087] = 256.into();
        for result in [
            "null".to_owned(),
            "[]".into(),
            MATERIAL.into(),
            material_json(1087),
            material_json(1089),
            oversized.to_string(),
            r#"{"kid":"a","material":[1.5]}"#.into(),
            material_json(1088).replace("fresh", "bad kid"),
            r#"[{"kid":"a"},{"kid":"b"}]"#.into(),
        ] {
            let error = extract_fixture(Ok(result)).expect_err("material refused");
            assert_eq!(error.reason, ExtractionFailureV1::InvalidMaterial);
            assert_eq!(error.script, None);
        }
    }

    #[test]
    fn every_script_failure_keeps_its_engine_code_and_maps_host_codes() {
        use ScriptErrorCode::*;
        for (script, host) in [
            (Cancelled, ProtectedErrorCode::Cancelled),
            (DeadlineExceeded, ProtectedErrorCode::DeadlineExceeded),
            (MissingContext, ProtectedErrorCode::MissingContext),
            (StaleContext, ProtectedErrorCode::StaleContext),
            (CapabilityUnavailable, ProtectedErrorCode::CapabilityUnavailable),
            (ScriptException, ProtectedErrorCode::CandidateInvalid),
            (ScriptSyntax, ProtectedErrorCode::CandidateInvalid),
            (HeapLimit, ProtectedErrorCode::CandidateInvalid),
            (StackLimit, ProtectedErrorCode::CandidateInvalid),
            (OutputLimit, ProtectedErrorCode::CandidateInvalid),
            (SourceLimit, ProtectedErrorCode::CandidateInvalid),
            (InvalidResult, ProtectedErrorCode::CandidateInvalid),
            (InvalidRequest, ProtectedErrorCode::CandidateInvalid),
        ] {
            let error = extract_fixture(Err(ScriptError::new(script))).expect_err("script failure");
            assert_eq!(error.reason, ExtractionFailureV1::ScriptFailed);
            assert_eq!(error.code, host, "{script:?}");
            assert_eq!(error.script, Some(script));
        }
    }

    #[test]
    fn host_retries_consume_allowance_before_plugin_resubmission() {
        use ito_rs::net_v3::MetaV3;
        let mut budget = ApiBudget::new();
        let mut response = NetResponseV3 {
            status: 403,
            headers: Default::default(),
            body: Vec::new(),
            final_url: "https://comix.li/api/v1/manga/1".into(),
            failure: None,
            meta: MetaV3 {
                transmissions: 4,
                rate_limit_retries_used: 2,
                challenge_recoveries_used: 1,
                redirects: 0,
                queue_wait_ms: 0,
            },
        };
        budget.consume(&response).expect("valid host metadata");
        assert_eq!(budget.remaining.transmissions, 2);
        assert_eq!(budget.remaining.rate_limit_retries, 0);
        assert_eq!(budget.remaining.challenge_recoveries, 0);
        response.meta.transmissions = 3;
        assert!(budget.consume(&response).is_err());
    }

    fn fixture_response(url: &str, body: &str) -> NetResponseV3 {
        NetResponseV3 {
            status: 200,
            headers: Default::default(),
            body: body.as_bytes().to_vec(),
            final_url: url.into(),
            failure: None,
            meta: ito_rs::net_v3::MetaV3 {
                transmissions: 1,
                rate_limit_retries_used: 0,
                challenge_recoveries_used: 0,
                redirects: 0,
                queue_wait_ms: 0,
            },
        }
    }

    const BOOTSTRAP_ALLOWANCE: AllowanceV3 = AllowanceV3 {
        transmissions: 4,
        rate_limit_retries: 0,
        challenge_recoveries: 0,
    };

    fn counted_response(
        budget: &mut ApiBudget,
        attempted: &std::cell::Cell<u8>,
        response: NetResponseV3,
        allowance: AllowanceV3,
    ) -> ito_rs::Result<NetResponseV3> {
        budget.send_with(allowance, |remaining| {
            assert!(response.meta.transmissions <= remaining.transmissions);
            attempted.set(attempted.get() + response.meta.transmissions);
            Ok(response)
        })
    }

    /// A cold extraction: the document, then the preloaded secure chunk.
    fn counted_extract(
        budget: &mut ApiBudget,
        attempted: &std::cell::Cell<u8>,
        first_transmissions: u8,
    ) -> std::result::Result<CandidateV1, ExtractError> {
        let mut calls = 0;
        extract_with(
            |url| {
                calls += 1;
                let body = match calls {
                    1 => "",
                    2 => SECURE,
                    _ => panic!("unexpected bootstrap request"),
                };
                let mut response = fixture_response(url, body);
                if calls == 1 {
                    response.meta.transmissions = first_transmissions;
                    response.meta.redirects = first_transmissions - 1;
                }
                counted_response(budget, attempted, response, BOOTSTRAP_ALLOWANCE)
                    .map_err(|_| ExtractError::from(ExtractionFailureV1::TransportFailed))
            },
            |_| Ok(vec!["/main-a-h.js".into(), "/secure-a-h2.js".into()]),
            |_| Ok(material_json(1088)),
        )
    }

    #[test]
    fn cold_bootstrap_and_waf_never_attempt_a_seventh_transmission() {
        for first_transmissions in [1, 2] {
            let attempted = std::cell::Cell::new(0);
            let mut budget = ApiBudget::new();
            counted_extract(&mut budget, &attempted, first_transmissions)
                .unwrap_or_else(|_| panic!("cold extraction fits"));
            // API refusal, WAF document, unsafe verify POST, then API replay. A redirect during
            // bootstrap exhausts the budget before the replay.
            for index in 0..4 {
                let result = counted_response(
                    &mut budget,
                    &attempted,
                    fixture_response(HOME_URL, ""),
                    AllowanceV3 {
                        transmissions: if index == 1 { 2 } else { 1 },
                        rate_limit_retries: 0,
                        challenge_recoveries: 0,
                    },
                );
                if index < usize::from(5 - first_transmissions) {
                    assert!(result.is_ok());
                } else {
                    assert!(matches!(result, Err(ito_rs::Error::Net(_))));
                }
                assert!(attempted.get() <= 6);
            }
            assert_eq!(attempted.get(), 6);
        }
    }

    #[test]
    fn exhausted_refresh_releases_cache_lease_without_another_transmission() {
        use ito_rs::protected::{self, ProtectedError, ProtectedValueV1};
        let attempted = std::cell::Cell::new(0);
        let mut budget = ApiBudget::new();
        counted_extract(&mut budget, &attempted, 1)
            .unwrap_or_else(|_| panic!("initial extraction"));
        for _ in 0..3 {
            counted_response(
                &mut budget,
                &attempted,
                fixture_response(
                    "https://comix.li/api/v1/manga/1",
                    r#"{"code":"key_retired"}"#,
                ),
                BOOTSTRAP_ALLOWANCE,
            )
            .expect("API traffic before the refresh");
        }
        let lease = "a".repeat(32);
        let mut released = false;
        let result = protected::get_or_refresh(
            || {
                Ok(ProtectedValueV1::Lease {
                    lease: lease.clone(),
                    expires_in_ms: 1000,
                })
            },
            || {
                counted_extract(&mut budget, &attempted, 1)
                    .map_err(|error| (error.reason, ProtectedError::new(error.code)))
            },
            |_, _| panic!("partial extraction cannot publish"),
            |id, reason| {
                assert_eq!(id, lease);
                assert_eq!(reason, ExtractionFailureV1::TransportFailed);
                released = true;
                Ok(ProtectedValueV1::Released)
            },
        );
        assert!(result.is_err());
        assert!(released);
        assert_eq!(attempted.get(), 6);
        assert!(budget.ensure_remaining().is_err());
    }

    #[test]
    fn ready_cache_hit_does_not_spend_transmissions() {
        use ito_rs::protected::{self, ProtectedValueV1, SnapshotV1};
        let mut budget = ApiBudget::new();
        let attempted = std::cell::Cell::new(0);
        let result = protected::get_or_refresh(
            || {
                Ok(ProtectedValueV1::Ready {
                    snapshot: SnapshotV1 {
                        generation: "a".repeat(32),
                        build_id: "a".into(),
                        build_order: Some("0a".into()),
                        payload_b64: "e30=".into(),
                        expires_in_ms: 1000,
                    },
                })
            },
            || {
                counted_extract(&mut budget, &attempted, 1)
                    .map_err(|error| (error.reason, protected::ProtectedError::new(error.code)))
            },
            |_, _| panic!("cache hit must not commit"),
            |_, _| panic!("cache hit holds no lease"),
        );
        assert!(result.is_ok());
        assert_eq!(budget.remaining.transmissions, 6);
        assert_eq!(attempted.get(), 0);
    }
}
