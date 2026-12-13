//! Same-origin bootstrap discovery and bounded adaptation of supported module forms.

use crate::key;
use crate::transport::{self, Features, Pace};
use crate::{BASE_URL, HOME_URL};
use ito_rs::html::Node;
use ito_rs::net::{NetResponse, Request};
use ito_rs::net_v3::{AllowanceV3, FetchKindV3, NetFailureV3, NetResponseV3};
use ito_rs::protected::ProtectedErrorCode;
use ito_rs::protected::{CandidateV1, ExtractionFailureV1};
use ress::Scanner;

pub(crate) struct ExtractError {
    pub(crate) reason: ExtractionFailureV1,
    pub(crate) code: ProtectedErrorCode,
}

impl From<ExtractionFailureV1> for ExtractError {
    fn from(reason: ExtractionFailureV1) -> Self {
        Self {
            reason,
            code: ProtectedErrorCode::CandidateInvalid,
        }
    }
}
use std::collections::BTreeSet;
use url::Url;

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

fn unique_asset(
    base: &Url,
    references: impl IntoIterator<Item = String>,
    prefix: &str,
) -> ExtractionResult<Url> {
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
        if asset_build(&resolved, prefix).is_some() {
            candidates.insert(resolved.to_string());
        }
    }
    if candidates.len() != 1 {
        return Err(ExtractionFailureV1::DiscoveryFailed);
    }
    Url::parse(candidates.first().expect("one candidate"))
        .map_err(|_| ExtractionFailureV1::DiscoveryFailed)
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

fn signing_url(base: &Url, source: &str) -> ExtractionResult<Url> {
    let references = tokens(source)?
        .iter()
        .filter(|t| t.string && t.text.contains("apicore-"))
        .map(string_value)
        .collect::<ExtractionResult<Vec<_>>>()?;
    unique_asset(base, references, "apicore-")
}

/// Adapt only the observed bundler's named helper import and local named exports.
fn program(source: &str, module_url: &Url, build: &str) -> ExtractionResult<String> {
    let tokens = tokens(source)?;
    if tokens
        .iter()
        .any(|t| t.identifier && t.text.starts_with("__ito_"))
    {
        return Err(ExtractionFailureV1::ModuleUnsupported);
    }
    let unsupported = || ExtractionFailureV1::ModuleUnsupported;
    let mut patches = Vec::new();
    let mut exports = Vec::new();
    let mut imports = 0;
    let mut export_lists = 0;
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        if !token.module_keyword {
            i += 1;
            continue;
        }
        let importing = token.text == "import";
        let start = token.start;
        i += 1;
        if tokens.get(i).map(|t| t.text) != Some("{") {
            return Err(unsupported());
        }
        i += 1;
        let mut bindings = Vec::new();
        while tokens.get(i).map(|t| t.text) != Some("}") {
            let original = tokens
                .get(i)
                .filter(|t| t.identifier)
                .ok_or_else(unsupported)?
                .text;
            i += 1;
            let local = if tokens.get(i).map(|t| t.text) == Some("as") {
                i += 1;
                let name = tokens
                    .get(i)
                    .filter(|t| t.identifier)
                    .ok_or_else(unsupported)?
                    .text;
                i += 1;
                name
            } else {
                original
            };
            bindings.push((original, local));
            match tokens.get(i).map(|t| t.text) {
                Some(",") => i += 1,
                Some("}") => {}
                _ => return Err(unsupported()),
            }
        }
        i += 1;
        let mut replacement = String::new();
        if importing {
            imports += 1;
            if imports != 1 || tokens.get(i).map(|t| t.text) != Some("from") {
                return Err(unsupported());
            }
            i += 1;
            let specifier = string_value(tokens.get(i).ok_or_else(unsupported)?)?;
            let dependency = resolve(module_url, &specifier).map_err(|_| unsupported())?;
            let name = dependency
                .path_segments()
                .and_then(|mut p| p.next_back())
                .ok_or_else(unsupported)?;
            if !name.starts_with(&format!("{build}-")) || !name.ends_with(".js") {
                return Err(unsupported());
            }
            i += 1;
            let mut seen = BTreeSet::new();
            for (original, local) in bindings {
                let shim = match original {
                    "n" => "__ito_namespace",
                    "r" => "__ito_interop",
                    "t" => "__ito_common",
                    _ => return Err(unsupported()),
                };
                if !seen.insert(original) {
                    return Err(unsupported());
                }
                replacement.push_str(&format!("const {local}={shim};"));
            }
            if seen.len() != 3 {
                return Err(unsupported());
            }
        } else {
            export_lists += 1;
            if export_lists != 1 {
                return Err(unsupported());
            }
            exports.extend(bindings.into_iter().map(|(original, _)| original));
        }
        if tokens.get(i).map(|t| t.text) == Some(";") {
            i += 1;
        } else {
            return Err(unsupported());
        }
        patches.push((start, tokens[i - 1].end, replacement));
    }
    if imports != 1 || export_lists != 1 {
        return Err(unsupported());
    }
    let mut out = String::from(SHIMS);
    let mut copied = 0;
    for (start, end, replacement) in patches {
        out.push_str(&source[copied..start]);
        out.push_str(&replacement);
        copied = end;
    }
    out.push_str(&source[copied..]);
    out.push_str("\n__ito_roots.push(");
    out.push_str(&exports.join(","));
    out.push_str(");\n");
    // Global-script var bindings may contain a non-exported signing object.
    out.push_str("__ito_roots.push(globalThis);\n");
    out.push_str(EXTRACT);
    if out.len() > SOURCE_LIMIT {
        return Err(unsupported());
    }
    Ok(out)
}

// These compute-only shims implement the supported bundler helper interfaces and the
// minimum browser-global surface the signing module touches while it initializes.
// `window`/`self` alias the engine's global object. Timer functions only hand out
// increasing ids: the engine has no event loop, so callbacks are never invoked and
// clear* are no-ops. Window event registration is inert (listeners are never called).
// `document` is an empty page: queries find nothing and no element can be created.
// `navigator.product` marks a non-standard browser so the bundled HTTP client does not
// probe URL or cookie APIs. `location` is the fixed approved site origin. No DOM, transport, cookie, or external module loader is exposed.
const SHIMS: &str = r#""use strict";
const __ito_roots=[];
globalThis.window=globalThis;globalThis.self=globalThis;
{let id=0;globalThis.setTimeout=globalThis.setInterval=()=>++id;globalThis.clearTimeout=globalThis.clearInterval=()=>{};}
globalThis.addEventListener=globalThis.removeEventListener=()=>{};globalThis.dispatchEvent=()=>true;
globalThis.navigator={userAgent:'',product:'ReactNative'};globalThis.document={addEventListener(){},removeEventListener(){},querySelector:()=>null,querySelectorAll:()=>[],createElement:()=>null,body:null,head:null,documentElement:null};
globalThis.location={protocol:'https:',host:'comix.li',hostname:'comix.li',origin:'https://comix.li',href:'https://comix.li/',pathname:'/',search:'',hash:''};
const __ito_common=(initialize)=>{let module;return ()=>{if(!module){module={exports:{}};initialize(module.exports,module);__ito_roots.push(module.exports);}return module.exports;};};
const __ito_namespace=(getters)=>{const target={};Object.defineProperty(target,'__esModule',{value:true});for(const name of Object.keys(getters))Object.defineProperty(target,name,{get:getters[name],enumerable:true});return target;};
const __ito_interop=(value,node)=>{const target=Object.create(value==null?null:Object.getPrototypeOf(value));if(node||!value||!value.__esModule)Object.defineProperty(target,'default',{value,enumerable:true});if(value!=null)for(const name of Object.getOwnPropertyNames(value))if(!Object.prototype.hasOwnProperty.call(target,name))Object.defineProperty(target,name,{get:()=>value[name],enumerable:true});return target;};
"#;
const EXTRACT: &str = r#"
(()=>{const seen=new Set(),candidates=new Map();let visited=0,invalid=false;
function visit(value,depth){if(value===null||(typeof value!=='object'&&typeof value!=='function')||seen.has(value)||depth>3)return;seen.add(value);if(++visited>4096)throw 0;
if(typeof value.kid==='string'&&typeof value.material==='function'){const raw=value.material();if(!raw||raw.length!==1088){invalid=true;return;}const material=Array.from(raw);if(!material.every(n=>Number.isInteger(n)&&n>=0&&n<=255)){invalid=true;return;}const text=JSON.stringify({kid:value.kid,material});candidates.set(text,text);}
for(const name of Object.keys(value))visit(value[name],depth+1);}
for(const root of __ito_roots)visit(root,0);if(invalid||candidates.size!==1)return 'null';return candidates.values().next().value;})();
"#;

pub(crate) fn extract(
    budget: &mut ApiBudget,
    features: Features,
) -> std::result::Result<CandidateV1, ExtractError> {
    extract_with(
        |url| fetch(url, budget, features),
        |body| {
            let nodes = Node::new(body)
                .select("script[src]")
                .map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
            let mut references = Vec::new();
            for node in nodes {
                if let Some(reference) = node
                    .attr("src")
                    .map_err(|_| ExtractionFailureV1::DiscoveryFailed)?
                {
                    references.push(reference);
                }
            }
            Ok(references)
        },
        |source| ito_rs::script::evaluate(source, ito_rs::script::MAX_TIMEOUT_MS, 65536),
    )
}

fn extract_with(
    mut fetch: impl FnMut(&str) -> std::result::Result<NetResponseV3, ExtractError>,
    mut scripts: impl FnMut(&[u8]) -> ExtractionResult<Vec<String>>,
    mut evaluate: impl FnMut(&str) -> std::result::Result<String, ito_rs::script::ScriptError>,
) -> std::result::Result<CandidateV1, ExtractError> {
    let document = fetch(HOME_URL)?;
    let base = Url::parse(&document.final_url).map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
    if !approved(&base) {
        return Err(ExtractionFailureV1::DiscoveryFailed.into());
    }
    let references = scripts(&document.body)?;
    let main = unique_asset(&base, references, "main-")?;
    let build = asset_build(&main, "main-").ok_or(ExtractionFailureV1::DiscoveryFailed)?;
    let main_response = fetch(main.as_str())?;
    let main_base =
        Url::parse(&main_response.final_url).map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
    if !approved(&main_base) {
        return Err(ExtractionFailureV1::DiscoveryFailed.into());
    }
    if asset_build(&main_base, "main-").as_deref() != Some(&build) {
        return Err(ExtractionFailureV1::DiscoveryFailed.into());
    }
    let source = std::str::from_utf8(&main_response.body)
        .map_err(|_| ExtractionFailureV1::ModuleUnsupported)?;
    let signing = signing_url(&main_base, source)?;
    if asset_build(&signing, "apicore-").as_deref() != Some(&build) {
        return Err(ExtractionFailureV1::DiscoveryFailed.into());
    }
    let module = fetch(signing.as_str())?;
    let module_url =
        Url::parse(&module.final_url).map_err(|_| ExtractionFailureV1::DiscoveryFailed)?;
    if !approved(&module_url) || asset_build(&module_url, "apicore-").as_deref() != Some(&build) {
        return Err(ExtractionFailureV1::DiscoveryFailed.into());
    }
    let source =
        std::str::from_utf8(&module.body).map_err(|_| ExtractionFailureV1::ModuleUnsupported)?;
    let adapted = program(source, &module_url, &build)?;
    let text = evaluate(&adapted).map_err(|error| {
        use ito_rs::script::ScriptErrorCode;
        let code = match error.code() {
            ScriptErrorCode::Cancelled => ProtectedErrorCode::Cancelled,
            ScriptErrorCode::DeadlineExceeded => ProtectedErrorCode::DeadlineExceeded,
            ScriptErrorCode::MissingContext => ProtectedErrorCode::MissingContext,
            ScriptErrorCode::StaleContext => ProtectedErrorCode::StaleContext,
            ScriptErrorCode::CapabilityUnavailable => ProtectedErrorCode::CapabilityUnavailable,
            _ => ProtectedErrorCode::CandidateInvalid,
        };
        ExtractError {
            reason: ExtractionFailureV1::ScriptFailed,
            code,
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

    fn base() -> Url {
        Url::parse("https://comix.li/assets/main-a-h.js").expect("fixture URL")
    }

    #[test]
    fn resolved_duplicate_spellings_are_one_candidate_but_queries_are_distinct() {
        let url = signing_url(
            &base(),
            r#"const deps=['apicore-a-h.js','./apicore-a-h.js'];"#,
        )
        .expect("same resolved module");
        assert_eq!(url.as_str(), "https://comix.li/assets/apicore-a-h.js");
        assert!(signing_url(&base(), r#"['apicore-a-h.js?v=1','./apicore-a-h.js?v=2']"#).is_err());
        assert!(signing_url(&base(), r#"['https://evil.test/apicore-a-h.js']"#).is_err());
        assert!(signing_url(&base(), r#"['https://comix.to/apicore-a-h.js']"#).is_err());
    }

    #[test]
    fn module_changes_and_ambiguous_candidates_fail_closed() {
        assert!(signing_url(&base(), "'apicore-a-h.js';'apicore-a-other.js'").is_err());
        assert!(program("export default 1;", &base(), "a").is_err());
        assert!(program("import x from './a-h.js';export{x};", &base(), "a").is_err());
        assert!(
            program(
                "import{n as x,r as y,t as z}from'./a-h.js';export{x}from'./another.js';",
                &base(),
                "a"
            )
            .is_err()
        );
    }

    #[test]
    fn token_aware_adaptation_preserves_literals_comments_regex_and_templates() {
        let source = r#"import{n as a,r as b,t as c}from'./a-h.js';const s='export{x};';const r=/import\{x\}/;const t=`export{x}`;/* export{x}; */export{s as z};"#;
        let adapted = program(source, &base(), "a").expect("supported module");
        assert!(adapted.contains("const s='export{x};'"));
        assert!(adapted.contains("/import\\{x\\}/"));
        assert!(adapted.contains("`export{x}`"));
        assert!(!adapted.contains("export{s as z};"));
        assert!(adapted.contains("__ito_roots.push(s)"));
    }

    #[test]
    fn synthetic_modules_are_discovered_and_supported_without_executing_source() {
        let main_url =
            Url::parse("https://comix.li/assets/dist/main-x1-AAAA.js").expect("fixture URL");
        let module = signing_url(
            &main_url,
            include_str!("../tests/fixtures/bootstrap-main.js"),
        )
        .expect("captured main");
        assert_eq!(
            module.as_str(),
            "https://comix.li/assets/dist/apicore-x1-BBBB.js"
        );
        let adapted = program(
            include_str!("../tests/fixtures/bootstrap-apicore.js"),
            &module,
            "x1",
        )
        .expect("supported captured module");
        assert!(adapted.len() <= SOURCE_LIMIT);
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
                    2 => "'./apicore-a-h.js'",
                    3 => {
                        "import{n as x,r as y,t as z}from'./a-helper.js';const key={};export{key};"
                    }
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
            |_| Ok(vec!["/main-a-h.js".into()]),
            |_| Ok(serde_json::json!({"kid":"fixture","material":vec![7;1088]}).to_string()),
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
            // bootstrap exhausts the budget before POST; otherwise it exhausts before replay.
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
                if index < usize::from(4 - first_transmissions) {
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
        counted_response(
            &mut budget,
            &attempted,
            fixture_response(
                "https://comix.li/api/v1/manga/1",
                r#"{"code":"key_retired"}"#,
            ),
            BOOTSTRAP_ALLOWANCE,
        )
        .expect("signature refusal");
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

    #[test]
    fn extraction_uses_actual_response_locations_and_validates_payload() {
        let mut calls = 0;
        let result = extract_with(|url| {
            calls += 1;
            match calls {
                1 => Ok(fixture_response("https://comix.li/landing/home", "")),
                2 => {
                    assert_eq!(url, "https://comix.li/landing/assets/main-a-h.js");
                    Ok(fixture_response("https://comix.li/actual/main-a-h.js", "'./apicore-a-h.js';"))
                },
                3 => {
                    assert_eq!(url, "https://comix.li/actual/apicore-a-h.js");
                    Ok(fixture_response(url, "import{n as x,r as y,t as z}from'./a-helper.js';const key={};export{key};"))
                },
                _ => panic!("extraction exceeded bootstrap request budget"),
            }
        }, |_| Ok(vec!["assets/main-a-h.js".into()]), |source| {
            assert!(source.contains("__ito_common"));
            Ok(serde_json::json!({"kid":"fresh","material":vec![7;1088]}).to_string())
        }).unwrap_or_else(|_| panic!("supported fake extraction"));
        assert_eq!(calls, 3);
        assert_eq!(result.build_id, "a");
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&result.payload_b64)
            .expect("canonical payload");
        assert_eq!(
            key::SigningKey::parse(&bytes)
                .expect("validated material")
                .kid,
            "fresh"
        );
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
                Err(ExtractError {
                    reason: ExtractionFailureV1::DiscoveryFailed,
                    ..
                })
            ));
        }
        let result = extract_with(
            |_| {
                Err(ExtractError {
                    reason: ExtractionFailureV1::TransportFailed,
                    code: ProtectedErrorCode::Cancelled,
                })
            },
            |_| panic!("transport cancelled"),
            |_| panic!("transport cancelled"),
        );
        assert!(matches!(
            result,
            Err(ExtractError {
                code: ProtectedErrorCode::Cancelled,
                ..
            })
        ));
    }

    fn extract_fixture(
        result: std::result::Result<String, ito_rs::script::ScriptError>,
    ) -> std::result::Result<CandidateV1, ExtractError> {
        let mut replies = std::collections::VecDeque::from([
            fixture_response(HOME_URL, ""),
            fixture_response("https://comix.li/main-a-h.js", "'./apicore-a-h.js'"),
            fixture_response(
                "https://comix.li/apicore-a-h.js",
                "import{n as x,r as y,t as z}from'./a-helper.js';const key={};export{key};",
            ),
        ]);
        extract_with(
            |_| Ok(replies.pop_front().expect("three bootstrap replies")),
            |_| Ok(vec!["/main-a-h.js".into()]),
            |_| result.clone(),
        )
    }

    #[test]
    fn script_failure_and_invalid_or_ambiguous_material_are_distinct_failures() {
        for result in [
            "null",
            "[]",
            r#"{"kid":"a","material":[1.5]}"#,
            r#"[{"kid":"a"},{"kid":"b"}]"#,
        ] {
            let error = extract_fixture(Ok(result.into())).expect_err("material refused");
            assert_eq!(error.reason, ExtractionFailureV1::InvalidMaterial);
        }
        let error = extract_fixture(Err(ito_rs::script::ScriptError::new(
            ito_rs::script::ScriptErrorCode::ScriptException,
        )))
        .expect_err("script failure");
        assert_eq!(error.reason, ExtractionFailureV1::ScriptFailed);
        let error = extract_fixture(Err(ito_rs::script::ScriptError::new(
            ito_rs::script::ScriptErrorCode::Cancelled,
        )))
        .expect_err("cancelled extraction");
        assert_eq!(error.code, ProtectedErrorCode::Cancelled);
    }
}
