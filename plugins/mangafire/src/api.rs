//! Signed, decrypted access to the site's `/api/v2` endpoints.
//!
//! A call is signed with the current key set, sent, and its body decrypted when the site marks it
//! encrypted. Two server answers are recoverable and each is recovered from once per batch: the
//! keys were retired (read them again) and the human check is required (show it to the user).

use std::cell::RefCell;

use ito_rs::net::{NetResponse, Request};
use ito_rs::webview::Webview;
use ito_rs::{Error, Result};
use serde::Deserialize;

use crate::keys::{self, Keys, Snapshot};
use crate::{BASE_URL, body, sign};

/// What the user is told when the human check cannot be completed.
const VERIFICATION: &str = "MangaFire needs a verification check. Open MangaFire in the app, complete the check, then try again.";

/// Page shown to the user: waits until the site stops asking for the check, or gives up. The
/// `itoShowPage` reply says whether the host showed the page.
const SOLVE_SCRIPT: &str = r##"//# ito-async
const shown = await window.webkit.messageHandlers.itoShowPage.postMessage({});
if (!shown) return 'refused';
const deadline = Date.now() + 150000;
while (Date.now() < deadline) {
  await new Promise((resolve) => setTimeout(resolve, 1500));
  try {
    const response = await fetch('/api/v2/filter-options', { credentials: 'include', headers: { Accept: 'application/json' } });
    let blocked = false;
    if (response.status === 403) blocked = (await response.text()).includes('captcha_required');
    if (!blocked) return 'solved';
  } catch (e) {}
}
return 'timeout';
"##;

/// One API request: a path under `/api/v2` and its query parameters in the order they are sent.
#[derive(Clone, Debug)]
pub struct Call {
    path: String,
    params: Vec<(String, String)>,
}

impl Call {
    pub fn new(path: impl Into<String>, params: &[(&str, String)]) -> Self {
        Self {
            path: path.into(),
            params: params
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone()))
                .collect(),
        }
    }

    pub fn owned(path: impl Into<String>, params: Vec<(String, String)>) -> Self {
        Self {
            path: path.into(),
            params,
        }
    }
}

/// The recoverable and final ways a response can fail.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    KeyRetired,
    Captcha,
    NotFound,
    /// An unexpected status. `code` is the API's short error code and `content_type` the response
    /// type; neither carries anything from the body beyond that code.
    Http {
        status: i32,
        code: Option<String>,
        content_type: Option<String>,
    },
    Body(&'static str),
}

impl Failure {
    /// The error shown to the user. `context` states how the request was signed and never holds
    /// key material, signatures or addresses.
    fn into_error(self, context: &str) -> Error {
        match self {
            Failure::KeyRetired => Error::Host(format!(
                "MangaFire rejected its signing keys ({context}). Try again."
            )),
            Failure::Captcha => Error::NeedsLogin(VERIFICATION.into()),
            Failure::NotFound => Error::NotFound("MangaFire does not have that page.".into()),
            Failure::Http { status: 429, .. } => {
                Error::Server("MangaFire is limiting requests. Try again shortly.".into())
            }
            Failure::Http {
                status,
                code,
                content_type,
            } => Error::Server(format!(
                "MangaFire API returned HTTP {status} (code {}, type {}; {context})",
                code.as_deref().unwrap_or("none"),
                content_type.as_deref().unwrap_or("none"),
            )),
            Failure::Body(what) => Error::Host(format!(
                "MangaFire sent a response that could not be read: {what} ({context})"
            )),
        }
    }
}

/// A short token made only of characters that cannot carry secrets or markup.
fn token(text: &str, max: usize) -> Option<String> {
    let valid = !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./;= ".contains(&b));
    valid.then(|| text.to_string())
}

/// The API's error code: its `code` or `error` field, or the number of a Cloudflare `error-NNNN`
/// type. Nothing else from the body is read.
fn error_code(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    ["code", "error"]
        .iter()
        .filter_map(|field| value.get(field)?.as_str())
        .find_map(|code| token(code, 40))
        .or_else(|| {
            let kind = value.get("type")?.as_str()?;
            let tail = kind.trim_end_matches('/').rsplit('/').next()?;
            (tail.starts_with("error-") && tail[6..].bytes().all(|b| b.is_ascii_digit()))
                .then(|| format!("cloudflare-{}", &tail[6..]))
        })
}

fn header<'a>(response: &'a NetResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

fn http_failure(response: &NetResponse, body: &[u8]) -> Failure {
    Failure::Http {
        status: response.status,
        code: error_code(body),
        content_type: header(response, "content-type").and_then(|value| token(value, 60)),
    }
}

/// Turns a response into its JSON body, or says why not.
fn classify(response: &NetResponse, key: &[u8; 32]) -> std::result::Result<Vec<u8>, Failure> {
    let encrypted = header(response, "x-enc") == Some("1");
    let body = if encrypted {
        match body::decrypt(key, &response.body) {
            Ok(plain) => plain,
            // An error status may carry a plain body even when the success path is encrypted.
            Err(_) if !(200..300).contains(&response.status) => response.body.clone(),
            Err(body::BodyError::Unauthenticated) => {
                return Err(Failure::Body("not authenticated"));
            }
            Err(body::BodyError::Truncated) => return Err(Failure::Body("truncated")),
            Err(body::BodyError::Unrecognized) => return Err(Failure::Body("unrecognized format")),
        }
    } else {
        response.body.clone()
    };
    match response.status {
        200..=299 => Ok(body),
        403 => {
            let text = String::from_utf8_lossy(&body);
            if text.contains("key_retired") {
                Err(Failure::KeyRetired)
            } else if text.contains("captcha_required") {
                Err(Failure::Captcha)
            } else {
                Err(http_failure(response, &body))
            }
        }
        404 => Err(Failure::NotFound),
        _ => Err(http_failure(response, &body)),
    }
}

/// What the request loop needs from the outside world.
trait Env {
    fn keys(&mut self) -> Result<Keys>;
    /// Drops the current keys because the server rejected them.
    fn reject_keys(&mut self);
    /// The current time in Unix seconds, as the server sees it.
    fn unix_now(&mut self) -> Result<i64>;
    fn send_all(&mut self, urls: &[String]) -> Vec<Result<NetResponse>>;
    /// Shows the human check until the user completes it.
    fn solve_captcha(&mut self) -> Result<()>;
    /// How requests are being signed, for error text.
    fn context(&self) -> String;
}

fn copy_error(error: &Error) -> Error {
    match error {
        Error::Net(text) => Error::Net(text.clone()),
        Error::NeedsLogin(text) => Error::NeedsLogin(text.clone()),
        Error::NeedsSetup(text) => Error::NeedsSetup(text.clone()),
        Error::Unauthorized(text) => Error::Unauthorized(text.clone()),
        Error::Server(text) => Error::Server(text.clone()),
        Error::NotFound(text) => Error::NotFound(text.clone()),
        other => Error::Host(other.to_string()),
    }
}

fn fetch_all_with(env: &mut impl Env, calls: &[Call]) -> Vec<Result<Vec<u8>>> {
    let mut results: Vec<Option<Result<Vec<u8>>>> = calls.iter().map(|_| None).collect();
    let mut pending: Vec<usize> = (0..calls.len()).collect();
    let (mut rotated, mut solved) = (false, false);
    while !pending.is_empty() {
        let prepared = env.keys().and_then(|keys| Ok((keys, env.unix_now()?)));
        let (keys, now) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                for &index in &pending {
                    results[index] = Some(Err(copy_error(&error)));
                }
                break;
            }
        };
        let mut urls = Vec::with_capacity(pending.len());
        let mut sendable = Vec::with_capacity(pending.len());
        for &index in &pending {
            match keys.signed_url(now, &calls[index].path, &calls[index].params) {
                Ok(url) => {
                    urls.push(url);
                    sendable.push(index);
                }
                Err(error) => results[index] = Some(Err(error)),
            }
        }
        let responses = env.send_all(&urls);
        let (mut retire, mut verify) = (Vec::new(), Vec::new());
        for (index, response) in sendable.into_iter().zip(responses) {
            match response.map(|response| classify(&response, keys.response_key())) {
                Ok(Ok(body)) => results[index] = Some(Ok(body)),
                Ok(Err(Failure::KeyRetired)) if !rotated => retire.push(index),
                Ok(Err(Failure::Captcha)) if !solved => verify.push(index),
                Ok(Err(failure)) => results[index] = Some(Err(failure.into_error(&env.context()))),
                Err(error) => results[index] = Some(Err(error)),
            }
        }
        if !retire.is_empty() {
            rotated = true;
            env.reject_keys();
        }
        if !verify.is_empty() {
            solved = true;
            if let Err(error) = env.solve_captcha() {
                for &index in &verify {
                    results[index] = Some(Err(copy_error(&error)));
                }
                verify.clear();
            }
        }
        pending = retire.into_iter().chain(verify).collect();
    }
    results
        .into_iter()
        .map(|result| {
            result.unwrap_or_else(|| Err(Error::Host("MangaFire request was not sent".into())))
        })
        .collect()
}

struct Session {
    snapshot: Snapshot,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static CLOCK: RefCell<Option<i64>> = const { RefCell::new(None) };
}

/// Forgets what one invocation learned. The server's clock and the key snapshot are read again
/// by the next invocation, because time passes between invocations on a reused instance.
pub fn begin_invocation() {
    SESSION.with(|session| *session.borrow_mut() = None);
    CLOCK.with(|clock| *clock.borrow_mut() = None);
}

fn request(url: &str) -> Request {
    let mut request = Request::get(url);
    request
        .header("Accept", "application/json")
        .header("Referer", &format!("{BASE_URL}/"))
        .header("X-Requested-With", "XMLHttpRequest");
    request
}

struct Live;

impl Env for Live {
    fn keys(&mut self) -> Result<Keys> {
        if let Some(keys) = SESSION.with(|s| s.borrow().as_ref().map(|s| s.snapshot.keys.clone())) {
            return Ok(keys);
        }
        let snapshot = keys::acquire()?;
        let keys = snapshot.keys.clone();
        SESSION.with(|s| *s.borrow_mut() = Some(Session { snapshot }));
        Ok(keys)
    }

    fn reject_keys(&mut self) {
        if let Some(session) = SESSION.with(|s| s.borrow_mut().take()) {
            keys::reject(&session.snapshot);
        }
    }

    fn unix_now(&mut self) -> Result<i64> {
        if let Some(now) = CLOCK.with(|c| *c.borrow()) {
            return Ok(now);
        }
        // No clock is available to a plugin, so the server's own `Date` header is the time source.
        // Any answer from the API carries it, including the refusal an unsigned request gets.
        let response = request(&format!("{BASE_URL}/api/v2/filter-options")).send()?;
        let now = header(&response, "date")
            .and_then(sign::parse_http_date)
            .ok_or_else(|| {
                let present = header(&response, "date").is_some();
                Error::Host(format!(
                    "MangaFire did not report a usable time (HTTP {}, Date header {})",
                    response.status,
                    if present { "unreadable" } else { "missing" }
                ))
            })?;
        CLOCK.with(|c| *c.borrow_mut() = Some(now));
        Ok(now)
    }

    fn send_all(&mut self, urls: &[String]) -> Vec<Result<NetResponse>> {
        let requests: Vec<Request> = urls.iter().map(|url| request(url)).collect();
        Request::send_all(&requests)
    }

    fn context(&self) -> String {
        let keys = SESSION.with(|s| s.borrow().as_ref().map(|s| s.snapshot.keys.describe()));
        let clock = if CLOCK.with(|c| c.borrow().is_some()) {
            "clock from Date header"
        } else {
            "no clock"
        };
        format!("{}; {clock}", keys.as_deref().unwrap_or("no keys"))
    }

    fn solve_captcha(&mut self) -> Result<()> {
        let unavailable = |_| Error::NeedsLogin(VERIFICATION.into());
        Webview::load_url(&format!("{BASE_URL}/@waf/solver")).map_err(unavailable)?;
        match Webview::execute_js(SOLVE_SCRIPT)
            .map_err(unavailable)?
            .as_str()
        {
            "solved" => Ok(()),
            _ => Err(Error::NeedsLogin(VERIFICATION.into())),
        }
    }
}

/// Sends `calls` together and returns each one's JSON body, in order.
pub fn fetch_all(calls: &[Call]) -> Vec<Result<Vec<u8>>> {
    fetch_all_with(&mut Live, calls)
}

pub fn fetch(call: Call) -> Result<Vec<u8>> {
    fetch_all(std::slice::from_ref(&call))
        .pop()
        .expect("one result per call")
}

/// Decodes one call's body.
pub fn decode<T: for<'de> Deserialize<'de>>(body: Result<Vec<u8>>) -> Result<T> {
    let bytes = body?;
    serde_json::from_slice(&bytes)
        .map_err(|error| Error::Host(format!("MangaFire sent unexpected data: {error}")))
}

/// Sends one call and decodes its JSON body.
pub fn get<T: for<'de> Deserialize<'de>>(path: &str, params: &[(&str, String)]) -> Result<T> {
    decode(fetch(Call::new(path, params)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::Aead;
    use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
    use std::collections::HashMap;

    fn response(status: i32, headers: &[(&str, &str)], body: &[u8]) -> NetResponse {
        NetResponse {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect::<HashMap<_, _>>(),
            body: body.to_vec(),
        }
    }

    fn encrypt(keys: &Keys, plain: &[u8]) -> Vec<u8> {
        let nonce = *b"unique nonce";
        let cipher = Aes256Gcm::new_from_slice(keys.response_key()).unwrap();
        let mut out = nonce.to_vec();
        out.extend(cipher.encrypt(Nonce::from_slice(&nonce), plain).unwrap());
        out
    }

    /// Answers each `send_all` from a script and records what the loop did.
    struct Fake {
        keys: Keys,
        rounds: Vec<Vec<NetResponse>>,
        sent: Vec<Vec<String>>,
        rejected: usize,
        solved: usize,
        solve_result: Option<Error>,
        key_error: Option<Error>,
    }

    impl Fake {
        fn new(rounds: Vec<Vec<NetResponse>>) -> Self {
            Self {
                keys: Keys::for_tests(),
                rounds,
                sent: Vec::new(),
                rejected: 0,
                solved: 0,
                solve_result: None,
                key_error: None,
            }
        }
    }

    impl Env for Fake {
        fn keys(&mut self) -> Result<Keys> {
            match &self.key_error {
                Some(error) => Err(copy_error(error)),
                None => Ok(self.keys.clone()),
            }
        }
        fn reject_keys(&mut self) {
            self.rejected += 1;
        }
        fn unix_now(&mut self) -> Result<i64> {
            Ok(1_700_000_000)
        }
        fn send_all(&mut self, urls: &[String]) -> Vec<Result<NetResponse>> {
            self.sent.push(urls.to_vec());
            let round = self.rounds.remove(0);
            assert_eq!(round.len(), urls.len(), "script must answer every request");
            round.into_iter().map(Ok).collect()
        }
        fn context(&self) -> String {
            "test context".into()
        }
        fn solve_captcha(&mut self) -> Result<()> {
            self.solved += 1;
            match &self.solve_result {
                Some(error) => Err(copy_error(error)),
                None => Ok(()),
            }
        }
    }

    fn calls(n: usize) -> Vec<Call> {
        (0..n)
            .map(|i| Call::new(format!("/titles/{i}"), &[("limit", "1".to_string())]))
            .collect()
    }

    #[test]
    fn plain_and_encrypted_bodies_are_both_returned_as_json() {
        let keys = Keys::for_tests();
        let plain = response(200, &[], br#"{"a":1}"#);
        assert_eq!(
            classify(&plain, keys.response_key()).unwrap(),
            br#"{"a":1}"#
        );
        let sealed = response(200, &[("x-enc", "1")], &encrypt(&keys, br#"{"b":2}"#));
        assert_eq!(
            classify(&sealed, keys.response_key()).unwrap(),
            br#"{"b":2}"#
        );
        // Header names arrive in whatever case the host reports.
        let shouting = response(200, &[("X-ENC", " 1 ")], &encrypt(&keys, br#"{"c":3}"#));
        assert_eq!(
            classify(&shouting, keys.response_key()).unwrap(),
            br#"{"c":3}"#
        );
    }

    #[test]
    fn undecryptable_success_bodies_fail_but_plain_error_bodies_are_still_read() {
        let keys = Keys::for_tests();
        let bad = response(200, &[("x-enc", "1")], &[7; 64]);
        assert!(matches!(
            classify(&bad, keys.response_key()),
            Err(Failure::Body(_))
        ));
        let retired = response(403, &[("x-enc", "1")], br#"{"error":"key_retired"}"#);
        assert_eq!(
            classify(&retired, keys.response_key()),
            Err(Failure::KeyRetired)
        );
    }

    #[test]
    fn statuses_map_to_failures() {
        let key = Keys::for_tests();
        let key = key.response_key();
        let status = |code, body: &str| classify(&response(code, &[], body.as_bytes()), key);
        assert_eq!(
            status(403, r#"{"error":"captcha_required"}"#),
            Err(Failure::Captcha)
        );
        assert_eq!(
            status(403, r#"{"error":"key_retired"}"#),
            Err(Failure::KeyRetired)
        );
        assert_eq!(
            status(403, "forbidden"),
            Err(Failure::Http {
                status: 403,
                code: None,
                content_type: None
            })
        );
        assert_eq!(status(404, "{}"), Err(Failure::NotFound));
        assert!(matches!(
            status(500, "{}"),
            Err(Failure::Http { status: 500, .. })
        ));
    }

    #[test]
    fn a_batch_is_signed_with_one_key_set_and_one_clock() {
        let mut env = Fake::new(vec![vec![
            response(200, &[], b"[1]"),
            response(200, &[], b"[2]"),
        ]]);
        let out = fetch_all_with(&mut env, &calls(2));
        assert_eq!(out[0].as_ref().unwrap(), b"[1]");
        assert_eq!(out[1].as_ref().unwrap(), b"[2]");
        assert_eq!(env.sent.len(), 1);
        assert!(env.sent[0][0].contains("/api/v2/titles/0?limit=1&vrf="));
        assert!(env.sent[0][1].contains("/api/v2/titles/1?limit=1&vrf="));
        let step = sign::step(1_700_000_000);
        assert!(
            env.sent[0]
                .iter()
                .all(|url| url.contains(&format!(".{step}.")))
        );
    }

    #[test]
    fn retired_keys_are_read_again_once_and_only_the_failed_calls_are_resent() {
        let mut env = Fake::new(vec![
            vec![
                response(200, &[], b"[1]"),
                response(403, &[], br#"{"error":"key_retired"}"#),
            ],
            vec![response(200, &[], b"[2]")],
        ]);
        let out = fetch_all_with(&mut env, &calls(2));
        assert_eq!(out[0].as_ref().unwrap(), b"[1]");
        assert_eq!(out[1].as_ref().unwrap(), b"[2]");
        assert_eq!(env.rejected, 1);
        assert_eq!(env.sent[1].len(), 1);
        assert!(env.sent[1][0].contains("/titles/1?"));
    }

    #[test]
    fn keys_retired_twice_fail_instead_of_looping() {
        let retired = || response(403, &[], br#"{"error":"key_retired"}"#);
        let mut env = Fake::new(vec![vec![retired()], vec![retired()]]);
        let out = fetch_all_with(&mut env, &calls(1));
        assert!(out[0].is_err());
        assert_eq!(env.rejected, 1);
        assert_eq!(env.sent.len(), 2);
    }

    #[test]
    fn the_human_check_is_shown_once_and_the_request_retried() {
        let mut env = Fake::new(vec![
            vec![response(403, &[], br#"{"error":"captcha_required"}"#)],
            vec![response(200, &[], b"[1]")],
        ]);
        let out = fetch_all_with(&mut env, &calls(1));
        assert_eq!(out[0].as_ref().unwrap(), b"[1]");
        assert_eq!(env.solved, 1);
        assert_eq!(env.rejected, 0);
    }

    #[test]
    fn a_check_that_cannot_be_completed_asks_the_user_to_verify() {
        let gate = || response(403, &[], br#"{"error":"captcha_required"}"#);
        let mut env = Fake::new(vec![vec![gate()]]);
        env.solve_result = Some(Error::NeedsLogin(VERIFICATION.into()));
        let out = fetch_all_with(&mut env, &calls(1));
        assert!(matches!(out[0], Err(Error::NeedsLogin(_))));
        // A check that was shown but did not stick is not shown a second time.
        let mut again = Fake::new(vec![vec![gate()], vec![gate()]]);
        let out = fetch_all_with(&mut again, &calls(1));
        assert!(matches!(out[0], Err(Error::NeedsLogin(_))));
        assert_eq!(again.solved, 1);
    }

    #[test]
    fn missing_keys_fail_every_call_with_the_same_reason() {
        let mut env = Fake::new(Vec::new());
        env.key_error = Some(Error::Host("keys unavailable".into()));
        let out = fetch_all_with(&mut env, &calls(3));
        assert_eq!(out.len(), 3);
        assert!(
            out.iter()
                .all(|r| matches!(r, Err(Error::Host(text)) if text.contains("keys unavailable")))
        );
        assert!(env.sent.is_empty());
    }

    #[test]
    fn not_found_is_a_final_per_call_error() {
        let mut env = Fake::new(vec![vec![
            response(404, &[], b"{}"),
            response(200, &[], b"[1]"),
        ]]);
        let out = fetch_all_with(&mut env, &calls(2));
        assert!(matches!(out[0], Err(Error::NotFound(_))));
        assert!(out[1].is_ok());
        assert_eq!(env.rejected, 0);
    }

    #[test]
    fn unexpected_statuses_report_status_code_and_type_only() {
        let key = Keys::for_tests();
        let reply = response(
            403,
            &[("Content-Type", "application/json")],
            br#"{"message":"Invalid token.","code":"invalid_token","secret":"hunter2"}"#,
        );
        let failure = classify(&reply, key.response_key()).unwrap_err();
        let Error::Server(text) = failure.into_error("2 keys harvested") else {
            panic!("expected a server error")
        };
        assert_eq!(
            text,
            "MangaFire API returned HTTP 403 (code invalid_token, type application/json; 2 keys harvested)"
        );
        assert!(!text.contains("hunter2") && !text.contains("Invalid token"));
    }

    #[test]
    fn error_codes_come_from_code_error_or_a_cloudflare_type() {
        assert_eq!(
            error_code(br#"{"error":"bad_vrf"}"#).as_deref(),
            Some("bad_vrf")
        );
        assert_eq!(
            error_code(br#"{"type":"https://developers.cloudflare.com/support/troubleshooting/http-status-codes/cloudflare-1xxx-errors/error-1010/","title":"Error 1010: Access denied"}"#).as_deref(),
            Some("cloudflare-1010")
        );
        // Anything that is not a short plain token is dropped rather than echoed.
        assert_eq!(error_code(br#"{"code":"<script>alert(1)</script>"}"#), None);
        assert_eq!(
            error_code(br#"{"code":"a very long code that is more than forty characters"}"#),
            None
        );
        assert_eq!(error_code(b"<html>Just a moment...</html>"), None);
        assert_eq!(error_code(br#"{"code":7}"#), None);
    }

    #[test]
    fn a_non_json_challenge_page_reports_its_content_type() {
        let key = Keys::for_tests();
        let reply = response(
            403,
            &[("content-type", "text/html; charset=UTF-8")],
            b"<html>Just a moment...</html>",
        );
        let Error::Server(text) = classify(&reply, key.response_key())
            .unwrap_err()
            .into_error("ctx")
        else {
            panic!("expected a server error")
        };
        assert!(
            text.contains("code none") && text.contains("type text/html; charset=UTF-8"),
            "{text}"
        );
    }
}
