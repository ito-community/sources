//! Cloudflare/WAF verification for Comix's `captcha_required` responses. The host owns the lease
//! and the pass cookie; this module drives only the site's documented challenge and verify
//! requests and reports the outcome to the lease.

use crate::BASE_URL;
use crate::key;
use crate::transport::{Features, Pace, WAF_PASS};
use ito_rs::net::{NetResponse, Request};
use ito_rs::net_v3::{AllowanceV3, FetchKindV3};
use ito_rs::protected::{ProtectedError, ProtectedErrorCode};
use ito_rs::verification::{
    self, Access, CookieRequirement, FailReason, Generation, Lease, TurnstileRequest, VerifyAck,
};
use ito_rs::{Error, Result};
use serde_json::{Value, json};

pub(crate) const VERIFICATION: &str = "Comix needs a verification before chapters can load. Open Comix in the browser and complete its verification check, then retry.";
const SCOPE: &str = "comix";
const CHALLENGE_PATH: &str = "/@waf/challenge";
const VERIFY_PATH: &str = "/@waf/verify";
const SITE_KEY_MAX: usize = 128;
const SITE_KEY_MARKER: &str = "sitekey:";
const CHALLENGE_ALLOWANCE: AllowanceV3 = AllowanceV3 {
    transmissions: 2,
    rate_limit_retries: 0,
    challenge_recoveries: 0,
};
const VERIFY_ALLOWANCE: AllowanceV3 = AllowanceV3 {
    transmissions: 1,
    rate_limit_retries: 0,
    challenge_recoveries: 0,
};

/// Operations on a host verification lease. Implemented by the SDK lease; tests substitute a
/// recorder because the SDK's generation and receipt values cannot be constructed outside it.
pub(crate) trait LeaseOps {
    fn solve(&self, request: &TurnstileRequest) -> std::result::Result<String, ProtectedError>;
    fn complete(
        self,
        ack: VerifyAck,
        cookie: CookieRequirement,
    ) -> std::result::Result<(), ProtectedError>;
    fn fail(self, reason: FailReason) -> std::result::Result<(), ProtectedError>;
}

impl LeaseOps for Lease {
    fn solve(&self, request: &TurnstileRequest) -> std::result::Result<String, ProtectedError> {
        self.solve_turnstile(request)
            .map(verification::Token::into_string)
    }

    fn complete(
        self,
        ack: VerifyAck,
        cookie: CookieRequirement,
    ) -> std::result::Result<(), ProtectedError> {
        // The receipt's `persisted` flag reports a cookie-store write failure, not a rollback;
        // the next request re-checks the pass cookie and the budget before retrying.
        Lease::complete(self, ack, cookie).map(|_| ())
    }

    fn fail(self, reason: FailReason) -> std::result::Result<(), ProtectedError> {
        Lease::fail(self, reason)
    }
}

/// The two WAF requests made during verification. Each call is one budgeted transmission.
pub(crate) trait Waf {
    fn challenge(&mut self) -> Result<NetResponse>;
    fn verify(&mut self, body: &[u8]) -> Result<NetResponse>;
}

/// Live WAF transport through the host's request policy.
pub(crate) struct WafHttp<'a> {
    budget: &'a mut crate::bootstrap::ApiBudget,
    features: Features,
}

impl<'a> WafHttp<'a> {
    pub(crate) fn new(features: Features, budget: &'a mut crate::bootstrap::ApiBudget) -> Self {
        Self { features, budget }
    }
}

impl Waf for WafHttp<'_> {
    fn challenge(&mut self) -> Result<NetResponse> {
        let mut request = Request::get(format!("{BASE_URL}{CHALLENGE_PATH}"));
        request.header("Accept", "text/html,application/xhtml+xml");
        self.budget.send(
            &request,
            self.features,
            FetchKindV3::Document,
            CHALLENGE_ALLOWANCE,
            Pace::Site,
        )
    }

    fn verify(&mut self, body: &[u8]) -> Result<NetResponse> {
        let mut request = Request::post(format!("{BASE_URL}{VERIFY_PATH}"));
        request
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Origin", BASE_URL)
            .header("Referer", "https://comix.to/home")
            .body(body);
        self.budget.send(
            &request,
            self.features,
            FetchKindV3::Xhr,
            VERIFY_ALLOWANCE,
            Pace::Site,
        )
    }
}

pub(crate) fn observe() -> Result<Option<Generation>> {
    verification::status(BASE_URL, SCOPE)
        .map_err(|error| map_protected(key::ProtectedStage::VerificationStatus, error))
}

pub(crate) fn acquire(observed: Option<&Generation>) -> Result<Access> {
    verification::acquire(BASE_URL, SCOPE, observed)
        .map_err(|error| map_protected(key::ProtectedStage::VerificationAcquire, error))
}

/// Solves the challenge and verifies it. `Ok` means the lease completed and the caller may
/// replay its request. A solve error returns without touching the lease, which the host
/// releases at invocation end without cooldown.
pub(crate) fn run<L: LeaseOps, W: Waf>(lease: L, waf: &mut W) -> Result<()> {
    let challenge = match waf.challenge() {
        Ok(response) if (200..300).contains(&response.status) => response,
        _ => return abandon(lease, FailReason::ChallengeUnparseable),
    };
    let Some(site_key) = parse_site_key(&challenge.body) else {
        return abandon(lease, FailReason::ChallengeUnparseable);
    };
    let token = lease
        .solve(&TurnstileRequest {
            challenge_url: format!("{BASE_URL}{CHALLENGE_PATH}"),
            site_key,
            action: None,
            cdata: None,
        })
        .map_err(|error| map_protected(key::ProtectedStage::VerificationSolve, error))?;
    let body = serde_json::to_vec(&json!({ "cf_turnstile_token": token }))
        .map_err(|_| Error::Host("Comix verification request could not be encoded.".into()))?;
    match waf.verify(&body) {
        Ok(response) if (200..300).contains(&response.status) && succeeded(&response.body) => {
            let ack = VerifyAck {
                status: response.status as u16,
                success: true,
            };
            let cookie = CookieRequirement {
                url: BASE_URL.into(),
                name: WAF_PASS.into(),
            };
            lease
                .complete(ack, cookie)
                .map_err(|error| map_protected(key::ProtectedStage::VerificationComplete, error))
        }
        Ok(_) => abandon(lease, FailReason::VerifyRejected),
        Err(_) => abandon(lease, FailReason::VerifyTransportFailed),
    }
}

fn abandon<L: LeaseOps>(lease: L, reason: FailReason) -> Result<()> {
    lease
        .fail(reason)
        .map_err(|error| map_protected(key::ProtectedStage::VerificationFail, error))?;
    Err(Error::NeedsLogin(VERIFICATION.into()))
}

fn succeeded(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .is_ok_and(|value| value.get("success") == Some(&Value::Bool(true)))
}

/// Reads the first `sitekey: '<value>'` (or double-quoted) marker from the challenge document.
pub(crate) fn parse_site_key(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    let start = text.find(SITE_KEY_MARKER)? + SITE_KEY_MARKER.len();
    let rest = text[start..].trim_start();
    let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let inner = &rest[quote.len_utf8()..];
    let value = &inner[..inner.find(quote)?];
    valid_site_key(value).then(|| value.to_owned())
}

fn valid_site_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= SITE_KEY_MAX
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Maps SDK verification errors. Foreground and cooldown states are login-actionable; the rest
/// keep the generic protected-source mapping.
fn map_protected(stage: key::ProtectedStage, error: ProtectedError) -> Error {
    match error.code() {
        ProtectedErrorCode::ForegroundRequired | ProtectedErrorCode::VerificationCooldown => {
            Error::NeedsLogin(VERIFICATION.into())
        }
        _ => key::protected_error(stage, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Debug, PartialEq)]
    enum Event {
        Solve {
            challenge_url: String,
            site_key: String,
        },
        Complete {
            status: u16,
            success: bool,
            url: String,
            name: String,
        },
        Fail(&'static str),
    }

    struct FakeLease<'a> {
        events: &'a RefCell<Vec<Event>>,
        token: std::result::Result<String, ProtectedError>,
    }

    impl LeaseOps for FakeLease<'_> {
        fn solve(&self, request: &TurnstileRequest) -> std::result::Result<String, ProtectedError> {
            self.events.borrow_mut().push(Event::Solve {
                challenge_url: request.challenge_url.clone(),
                site_key: request.site_key.clone(),
            });
            self.token.clone()
        }

        fn complete(
            self,
            ack: VerifyAck,
            cookie: CookieRequirement,
        ) -> std::result::Result<(), ProtectedError> {
            self.events.borrow_mut().push(Event::Complete {
                status: ack.status,
                success: ack.success,
                url: cookie.url,
                name: cookie.name,
            });
            Ok(())
        }

        fn fail(self, reason: FailReason) -> std::result::Result<(), ProtectedError> {
            let label = match reason {
                FailReason::ChallengeUnparseable => "challenge_unparseable",
                FailReason::VerifyRejected => "verify_rejected",
                FailReason::VerifyTransportFailed => "verify_transport",
                FailReason::CookieMissing => "cookie_missing",
                _ => "other",
            };
            self.events.borrow_mut().push(Event::Fail(label));
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeWaf {
        challenge: Option<NetResponse>,
        verify: Option<NetResponse>,
        posted: Vec<Vec<u8>>,
    }

    impl Waf for FakeWaf {
        fn challenge(&mut self) -> Result<NetResponse> {
            self.challenge
                .take()
                .ok_or_else(|| Error::Net("transport".into()))
        }

        fn verify(&mut self, body: &[u8]) -> Result<NetResponse> {
            self.posted.push(body.to_vec());
            self.verify
                .take()
                .ok_or_else(|| Error::Net("transport".into()))
        }
    }

    fn response(status: i32, body: &str) -> NetResponse {
        NetResponse {
            status,
            headers: HashMap::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn lease<'a>(events: &'a RefCell<Vec<Event>>, token: &str) -> FakeLease<'a> {
        FakeLease {
            events,
            token: Ok(token.into()),
        }
    }

    #[test]
    fn parse_site_key_reads_only_quoted_valid_values() {
        assert_eq!(
            parse_site_key(b"x sitekey: 'abc_D-9' y").as_deref(),
            Some("abc_D-9")
        );
        assert_eq!(parse_site_key(br#"sitekey: "k1""#).as_deref(), Some("k1"));
        assert_eq!(parse_site_key(b"sitekey: ''"), None);
        assert_eq!(parse_site_key(b"sitekey: 'bad key'"), None);
        assert_eq!(parse_site_key(b"sitekey: abc"), None);
        assert_eq!(parse_site_key(b"no marker"), None);
    }

    #[test]
    fn verified_challenge_completes_lease_and_posts_only_the_token() {
        let events = RefCell::new(Vec::new());
        let mut waf = FakeWaf {
            challenge: Some(response(200, "<script>sitekey: 'KEY'</script>")),
            verify: Some(response(200, r#"{"success":true}"#)),
            posted: Vec::new(),
        };
        run(lease(&events, "tok"), &mut waf).expect("verification completes");
        assert_eq!(
            waf.posted,
            vec![br#"{"cf_turnstile_token":"tok"}"#.to_vec()]
        );
        assert_eq!(
            events.into_inner(),
            vec![
                Event::Solve {
                    challenge_url: format!("{BASE_URL}/@waf/challenge"),
                    site_key: "KEY".into(),
                },
                Event::Complete {
                    status: 200,
                    success: true,
                    url: BASE_URL.into(),
                    name: "waf_pass".into(),
                },
            ]
        );
    }

    #[test]
    fn unusable_challenge_fails_lease_before_solving_or_verifying() {
        let unparseable = FakeWaf {
            challenge: Some(response(200, "no key here")),
            ..Default::default()
        };
        let transport = FakeWaf::default();
        for mut waf in [unparseable, transport] {
            let events = RefCell::new(Vec::new());
            let error = run(lease(&events, "tok"), &mut waf).expect_err("must fail");
            assert!(matches!(error, Error::NeedsLogin(_)));
            assert_eq!(
                events.into_inner(),
                vec![Event::Fail("challenge_unparseable")]
            );
            assert!(waf.posted.is_empty());
        }
    }

    #[test]
    fn solve_error_returns_without_failing_or_completing_the_lease() {
        let events = RefCell::new(Vec::new());
        let lease = FakeLease {
            events: &events,
            token: Err(ProtectedError::new(ProtectedErrorCode::SolveTimeout)),
        };
        let mut waf = FakeWaf {
            challenge: Some(response(200, "sitekey: 'KEY'")),
            verify: Some(response(200, r#"{"success":true}"#)),
            posted: Vec::new(),
        };
        let error = run(lease, &mut waf).expect_err("solve failure propagates");
        assert!(matches!(error, Error::Host(_)));
        assert_eq!(events.borrow().len(), 1);
        assert!(matches!(events.borrow()[0], Event::Solve { .. }));
        assert!(waf.posted.is_empty());
    }

    #[test]
    fn verify_transport_failure_fails_lease_after_one_post() {
        let events = RefCell::new(Vec::new());
        let mut waf = FakeWaf {
            challenge: Some(response(200, "sitekey: 'KEY'")),
            verify: None,
            posted: Vec::new(),
        };
        let error = run(lease(&events, "tok"), &mut waf).expect_err("must fail");
        assert!(matches!(error, Error::NeedsLogin(_)));
        assert_eq!(waf.posted.len(), 1);
        assert_eq!(
            events.borrow().last(),
            Some(&Event::Fail("verify_transport"))
        );
    }

    #[test]
    fn rejected_verification_fails_lease_with_rejection_reason() {
        let events = RefCell::new(Vec::new());
        let mut waf = FakeWaf {
            challenge: Some(response(200, "sitekey: 'KEY'")),
            verify: Some(response(200, r#"{"success":false}"#)),
            posted: Vec::new(),
        };
        let error = run(lease(&events, "tok"), &mut waf).expect_err("must fail");
        assert!(matches!(error, Error::NeedsLogin(_)));
        assert_eq!(
            events.borrow().last(),
            Some(&Event::Fail("verify_rejected"))
        );
    }

    #[test]
    fn foreground_and_cooldown_map_to_verification_login() {
        for code in [
            ProtectedErrorCode::ForegroundRequired,
            ProtectedErrorCode::VerificationCooldown,
        ] {
            assert!(matches!(
                map_protected(key::ProtectedStage::VerificationAcquire, ProtectedError::new(code)),
                Error::NeedsLogin(_)
            ));
        }
    }
}
