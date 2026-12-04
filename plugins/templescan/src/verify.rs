//! The site's verification, run through a host lease.
//!
//! A request that was sent as a browser would send it is normally not challenged. When one still
//! is, the host's lease solves the site's Turnstile widget and this module carries the token to
//! the site's verify endpoint, then reports the outcome to the lease. The host owns the lease and
//! the cookie the site sets; nothing here keeps either.

use crate::links::{HOME_URL, ORIGIN};
use crate::transport::Landed;
use crate::url;
use ito_rs::protected::{ProtectedError, ProtectedErrorCode};
use ito_rs::verification::{
    self, CookieRequirement, FailReason, Lease, TurnstileRequest, VerifyAck,
};
use ito_rs::{Error, Result};
use serde_json::json;

/// The site the host keeps verification for.
pub const SITE: &str = ORIGIN;
pub const SCOPE: &str = "turnstile";
/// The cookie the site sets once a verification is accepted.
const COOKIE: &str = "tt-challenge";
pub const VERIFY_PATH: &str = "/api/turnstile/verify";
const SCRIPT_MARKER: &str = "static/chunks/app/challenge/page-";
const SITE_KEY_PREFIX: &str = "0x4AAAA";
const SITE_KEY_MAX: usize = 128;

const NEEDS_FOREGROUND: &str = "Temple Scan asks for a verification check that Ito can only run while it is open. Keep Ito open and try again.";
const UNSUPPORTED: &str = "Temple Scan asks for a verification check that this version of Ito can't run. Update Ito and try again.";
const REFUSED: &str = "Temple Scan refused its verification on this device, so its pages can't be opened here right now. Try again later.";
const UNAVAILABLE: &str =
    "Temple Scan's verification is unavailable right now; try again in a moment.";
const CHANGED: &str = "Temple Scan changed its verification page, so this source can't complete it. Check for a source update.";
const COOLING: &str =
    "Ito paused Temple Scan's verification after a recent failure; try again in a few minutes.";
const STILL_CHALLENGED: &str =
    "Temple Scan still asks for verification after it was completed; try again in a moment.";

/// Operations on a host verification lease. The SDK lease implements them; tests substitute a
/// recorder because the SDK's lease cannot be built outside the host.
pub trait LeaseOps {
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
        // the retried request shows whether the pass took.
        Lease::complete(self, ack, cookie).map(|_| ())
    }

    fn fail(self, reason: FailReason) -> std::result::Result<(), ProtectedError> {
        Lease::fail(self, reason)
    }
}

/// What the host answered to a request for verification.
pub enum Pass<L> {
    /// Another call verified since this one began; the request can simply be retried.
    Verified,
    /// This call must verify.
    Lease(L),
}

/// The three requests a verification makes. Each is one budgeted request of the call.
pub trait Waf {
    /// The verification page at `path`. The site answers it from its verification address.
    fn page(&mut self, path: &str) -> Result<Landed>;
    /// A script of the site's build.
    fn script(&mut self, path: &str) -> Result<Landed>;
    /// The verification answer: sent once, never retried. `None` when no answer came from the
    /// site (the connection failed). An error means the request was interrupted before the
    /// site could judge it: the call was cancelled, or Ito is not in the foreground.
    fn verify(&mut self, body: &[u8]) -> Result<Option<Landed>>;
}

/// How the site took the verification answer.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Accepted(u16),
    /// The site refused the token: it is not retried and the device is not asked again.
    Rejected,
    /// The site or the connection failed; trying later may work.
    Unavailable,
}

fn verdict(answer: &Option<Landed>) -> Verdict {
    match answer {
        Some(landed) if (200..300).contains(&landed.status) => Verdict::Accepted(landed.status),
        Some(landed) if landed.status < 500 => Verdict::Rejected,
        _ => Verdict::Unavailable,
    }
}

/// Solves the verification for a request of `from` and has the site accept it. `Ok` means the
/// lease completed and the request may be sent once more.
///
/// A request that fails before the site judged anything returns its error with the lease
/// untouched, which the host releases without a cooldown. A page or key the source cannot read,
/// and the site's own refusal or failure, end the lease with the reason the host records.
pub fn run<L: LeaseOps, W: Waf>(lease: L, waf: &mut W, from: &str) -> Result<()> {
    let page = format!("/challenge?redirect={}", url::encode(from));
    let Some(site_key) = discover_site_key(waf, &page)? else {
        return abandon(lease, FailReason::ChallengeUnparseable, changed());
    };
    let token = lease
        .solve(&TurnstileRequest {
            challenge_url: format!("{ORIGIN}{page}"),
            site_key,
            action: None,
            cdata: None,
        })
        .map_err(map_protected)?;
    let body = serde_json::to_vec(&json!({ "token": token }))
        .map_err(|_| Error::Host("Temple Scan's verification could not be prepared".into()))?;
    let answer = waf.verify(&body)?;
    match verdict(&answer) {
        Verdict::Accepted(status) => {
            let ack = VerifyAck {
                status,
                success: true,
            };
            let cookie = CookieRequirement {
                url: HOME_URL.into(),
                name: COOKIE.into(),
            };
            lease.complete(ack, cookie).map_err(map_protected)
        }
        Verdict::Rejected => abandon(lease, FailReason::VerifyRejected, refused()),
        Verdict::Unavailable => abandon(lease, FailReason::VerifyTransportFailed, unavailable()),
    }
}

fn abandon<L: LeaseOps>(lease: L, reason: FailReason, error: Error) -> Result<()> {
    lease.fail(reason).map_err(map_protected)?;
    Err(error)
}

/// The site key from the verification page's script, or `None` when the page or the script is
/// not what the source reads. A request that cannot be made at all is an error.
fn discover_site_key<W: Waf>(waf: &mut W, page: &str) -> Result<Option<String>> {
    let landed = waf.page(page)?;
    if !(200..300).contains(&landed.status) {
        return Ok(None);
    }
    let Some(script) = challenge_script(&landed.body) else {
        return Ok(None);
    };
    let landed = waf.script(&script)?;
    // A script request the site sent to its verification page answers with that page.
    if !(200..300).contains(&landed.status) || landed.challenged {
        return Ok(None);
    }
    Ok(parse_site_key(&landed.body))
}

/// The path of the verification page's own script, named anywhere in the page.
pub fn challenge_script(page: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(page).ok()?;
    let mut rest = text;
    while let Some(at) = rest.find(SCRIPT_MARKER) {
        rest = &rest[at + SCRIPT_MARKER.len()..];
        let hash_len = rest.bytes().take_while(|byte| is_key_byte(*byte)).count();
        if hash_len > 0 && rest[hash_len..].starts_with(".js") {
            return Some(format!("/_next/{SCRIPT_MARKER}{}.js", &rest[..hash_len]));
        }
    }
    None
}

/// The Turnstile site key the verification script carries: `0x4AAAA` and the URL-safe
/// characters after it.
pub fn parse_site_key(script: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(script).ok()?;
    text.match_indices(SITE_KEY_PREFIX).find_map(|(at, _)| {
        let standalone = !text[..at].bytes().next_back().is_some_and(is_key_byte);
        let length = text[at..]
            .bytes()
            .take_while(|byte| is_key_byte(*byte))
            .count();
        (standalone && length > SITE_KEY_PREFIX.len() && length <= SITE_KEY_MAX)
            .then(|| text[at..at + length].to_owned())
    })
}

fn is_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// The error for a challenge that comes back after the verification of this call.
pub fn still_challenged() -> Error {
    Error::NeedsLogin(STILL_CHALLENGED.into())
}

/// The error for a host that cannot run the verification the site asks for.
pub fn unsupported() -> Error {
    Error::NeedsLogin(UNSUPPORTED.into())
}

fn refused() -> Error {
    Error::Server(REFUSED.into())
}

fn unavailable() -> Error {
    Error::Net(UNAVAILABLE.into())
}

fn changed() -> Error {
    Error::Host(CHANGED.into())
}

/// Maps the host's verification errors to what the user can act on.
pub fn map_protected(error: ProtectedError) -> Error {
    match error.code() {
        ProtectedErrorCode::ForegroundRequired | ProtectedErrorCode::InteractionDismissed => {
            Error::NeedsLogin(NEEDS_FOREGROUND.into())
        }
        ProtectedErrorCode::VerificationCooldown | ProtectedErrorCode::CacheCooldown => {
            Error::Server(COOLING.into())
        }
        ProtectedErrorCode::CapabilityUnavailable
        | ProtectedErrorCode::UnsupportedVersion
        | ProtectedErrorCode::UnsupportedOperation
        | ProtectedErrorCode::VerificationUnavailablePinned => unsupported(),
        ProtectedErrorCode::Cancelled
        | ProtectedErrorCode::DeadlineExceeded
        | ProtectedErrorCode::SolveTimeout => unavailable(),
        _ => Error::Host("Temple Scan's verification could not be completed; try again".into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Debug, PartialEq)]
    pub(crate) enum Event {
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

    pub(crate) type Events = Rc<RefCell<Vec<Event>>>;

    /// A lease that records what it is asked, as the SDK's cannot be built outside the host.
    pub(crate) struct FakeLease {
        pub(crate) events: Events,
        pub(crate) token: std::result::Result<String, ProtectedError>,
    }

    impl LeaseOps for FakeLease {
        fn solve(&self, request: &TurnstileRequest) -> std::result::Result<String, ProtectedError> {
            self.events.borrow_mut().push(Event::Solve {
                challenge_url: request.challenge_url.clone(),
                site_key: request.site_key.clone(),
            });
            assert!(request.action.is_none() && request.cdata.is_none());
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
                FailReason::VerifyTransportFailed => "verify_transport_failed",
                FailReason::CookieMissing => "cookie_missing",
                _ => "other",
            };
            self.events.borrow_mut().push(Event::Fail(label));
            Ok(())
        }
    }

    pub(crate) fn lease(events: &Events, token: &str) -> FakeLease {
        FakeLease {
            events: Rc::clone(events),
            token: Ok(token.into()),
        }
    }

    pub(crate) const PAGE: &str = "<html><head><script src=\"/_next/static/chunks/app/challenge/page-0a1b2c3d4e5f6071.js\" async=\"\"></script></head><body></body></html>";
    pub(crate) const SCRIPT_PATH: &str =
        "/_next/static/chunks/app/challenge/page-0a1b2c3d4e5f6071.js";
    pub(crate) const SCRIPT: &str = "(self.webpackChunk=[]).push([[1],{9:function(){render({sitekey:\"0x4AAAAAAFixture_key-1\",callback:go})}}])";

    fn landed(status: u16, body: &str) -> Landed {
        Landed {
            status,
            body: body.as_bytes().to_vec(),
            challenged: false,
        }
    }

    /// The three site requests as scripted answers; a missing one is a transport failure.
    #[derive(Default)]
    struct FakeWaf {
        page: Option<Landed>,
        script: Option<Landed>,
        verify: Option<Landed>,
        interruption: Option<Error>,
        requested: Vec<String>,
        posted: Vec<Vec<u8>>,
    }

    impl Waf for FakeWaf {
        fn page(&mut self, path: &str) -> Result<Landed> {
            self.requested.push(path.to_owned());
            self.page
                .take()
                .ok_or_else(|| Error::Net("transport".into()))
        }

        fn script(&mut self, path: &str) -> Result<Landed> {
            self.requested.push(path.to_owned());
            self.script
                .take()
                .ok_or_else(|| Error::Net("transport".into()))
        }

        fn verify(&mut self, body: &[u8]) -> Result<Option<Landed>> {
            self.posted.push(body.to_vec());
            match self.interruption.take() {
                Some(error) => Err(error),
                None => Ok(self.verify.take()),
            }
        }
    }

    fn working() -> FakeWaf {
        FakeWaf {
            page: Some(landed(200, PAGE)),
            script: Some(landed(200, SCRIPT)),
            verify: Some(landed(200, "")),
            ..FakeWaf::default()
        }
    }

    fn new_events() -> Events {
        Events::default()
    }

    #[test]
    fn the_site_key_is_read_from_the_script_and_only_when_well_formed() {
        assert_eq!(
            parse_site_key(br#"{sitekey:"0x4AAAAAAFixture_key-1",x:1}"#).as_deref(),
            Some("0x4AAAAAAFixture_key-1")
        );
        assert_eq!(
            parse_site_key(b"a='0x4AAAAbc'").as_deref(),
            Some("0x4AAAAbc")
        );
        // The prefix alone is not a key, nor is one glued to other identifier text.
        assert_eq!(parse_site_key(b"'0x4AAAA'"), None);
        assert_eq!(parse_site_key(b"x0x4AAAAabc"), None);
        assert_eq!(parse_site_key(b"no key here"), None);
        assert_eq!(parse_site_key(&[0xff, 0xfe]), None);
        // The first well-formed candidate wins over an earlier malformed one.
        assert_eq!(
            parse_site_key(b"zz0x4AAAAx '0x4AAAAgood'").as_deref(),
            Some("0x4AAAAgood")
        );
        let long = format!("'0x4AAAA{}'", "a".repeat(SITE_KEY_MAX));
        assert_eq!(parse_site_key(long.as_bytes()), None);
    }

    #[test]
    fn the_verification_script_is_found_in_markup_or_flight_data() {
        assert_eq!(
            challenge_script(PAGE.as_bytes()).as_deref(),
            Some(SCRIPT_PATH)
        );
        let flight = br#"1:I["1234",["static/chunks/app/challenge/page-AbC_-9.js"],"default"]"#;
        assert_eq!(
            challenge_script(flight).as_deref(),
            Some("/_next/static/chunks/app/challenge/page-AbC_-9.js")
        );
        assert_eq!(
            challenge_script(b"<script src='/_next/static/chunks/main.js'>"),
            None
        );
        // A name that is not a script of the page is skipped.
        assert_eq!(
            challenge_script(
                b"static/chunks/app/challenge/page-x.css static/chunks/app/challenge/page-y.js"
            )
            .as_deref(),
            Some("/_next/static/chunks/app/challenge/page-y.js")
        );
        assert_eq!(
            challenge_script(b"static/chunks/app/challenge/page-.js"),
            None
        );
    }

    #[test]
    fn the_site_verdict_is_told_by_status_and_transport() {
        let answer = |status| verdict(&Some(landed(status, "")));
        assert_eq!(answer(200), Verdict::Accepted(200));
        assert_eq!(answer(204), Verdict::Accepted(204));
        assert_eq!(answer(403), Verdict::Rejected);
        assert_eq!(answer(400), Verdict::Rejected);
        assert_eq!(answer(302), Verdict::Rejected);
        assert_eq!(answer(500), Verdict::Unavailable);
        assert_eq!(answer(503), Verdict::Unavailable);
        assert_eq!(verdict(&None), Verdict::Unavailable);
    }

    #[test]
    fn an_accepted_verification_posts_only_the_token_and_completes_with_the_site_cookie() {
        let events = new_events();
        let mut waf = working();
        run(lease(&events, "tok"), &mut waf, "/comics").expect("verification completes");
        assert_eq!(
            waf.requested,
            [
                "/challenge?redirect=%2Fcomics".to_owned(),
                SCRIPT_PATH.to_owned()
            ]
        );
        assert_eq!(waf.posted, vec![br#"{"token":"tok"}"#.to_vec()]);
        assert_eq!(
            *events.borrow(),
            [
                Event::Solve {
                    challenge_url: "https://templetoons.com/challenge?redirect=%2Fcomics".into(),
                    site_key: "0x4AAAAAAFixture_key-1".into(),
                },
                Event::Complete {
                    status: 200,
                    success: true,
                    url: "https://templetoons.com/".into(),
                    name: "tt-challenge".into(),
                },
            ]
        );
    }

    #[test]
    fn a_rejected_verification_ends_the_lease_and_says_so_without_asking_again() {
        for status in [403, 400, 401] {
            let events = new_events();
            let mut waf = FakeWaf {
                verify: Some(landed(status, "Forbidden")),
                ..working()
            };
            let error = run(lease(&events, "tok"), &mut waf, "/").expect_err("must fail");
            assert!(
                matches!(&error, Error::Server(message) if message.contains("refused its verification")),
                "{error:?}"
            );
            // The token is posted once; nothing retries it.
            assert_eq!(waf.posted.len(), 1);
            assert_eq!(
                events.borrow().last(),
                Some(&Event::Fail("verify_rejected"))
            );
            assert_eq!(events.borrow().len(), 2);
        }
    }

    #[test]
    fn a_failing_site_or_connection_ends_the_lease_as_a_temporary_failure() {
        let events = new_events();
        let mut waf = FakeWaf {
            verify: Some(landed(503, "")),
            ..working()
        };
        let error = run(lease(&events, "tok"), &mut waf, "/").expect_err("must fail");
        assert!(matches!(error, Error::Net(_)));
        assert_eq!(
            events.borrow().last(),
            Some(&Event::Fail("verify_transport_failed"))
        );

        let events = new_events();
        let mut waf = FakeWaf {
            verify: None,
            ..working()
        };
        let error = run(lease(&events, "tok"), &mut waf, "/").expect_err("must fail");
        assert!(matches!(error, Error::Net(_)));
        assert_eq!(waf.posted.len(), 1);
        assert_eq!(
            events.borrow().last(),
            Some(&Event::Fail("verify_transport_failed"))
        );
    }

    #[test]
    fn an_unreadable_page_or_key_ends_the_lease_before_solving_or_posting() {
        let unreadable = [
            FakeWaf {
                page: Some(landed(200, "<html>no script</html>")),
                ..working()
            },
            FakeWaf {
                page: Some(landed(403, PAGE)),
                ..working()
            },
            FakeWaf {
                script: Some(landed(200, "no key in this script")),
                ..working()
            },
            FakeWaf {
                script: Some(landed(404, SCRIPT)),
                ..working()
            },
            FakeWaf {
                script: Some(Landed {
                    challenged: true,
                    ..landed(200, SCRIPT)
                }),
                ..working()
            },
        ];
        for mut waf in unreadable {
            let events = new_events();
            let error = run(lease(&events, "tok"), &mut waf, "/").expect_err("must fail");
            assert!(matches!(error, Error::Host(_)), "{error:?}");
            assert_eq!(*events.borrow(), [Event::Fail("challenge_unparseable")]);
            assert!(waf.posted.is_empty());
        }
    }

    #[test]
    fn a_transport_failure_before_the_site_judged_leaves_the_lease_untouched() {
        for mut waf in [
            FakeWaf {
                page: None,
                ..working()
            },
            FakeWaf {
                script: None,
                ..working()
            },
        ] {
            let events = new_events();
            let error = run(lease(&events, "tok"), &mut waf, "/").expect_err("must fail");
            assert!(matches!(error, Error::Net(_)));
            assert!(events.borrow().is_empty());
            assert!(waf.posted.is_empty());
        }
    }

    #[test]
    fn an_interrupted_answer_leaves_the_lease_untouched_and_says_why() {
        let foreground = Error::NeedsLogin("keep Ito open".into());
        let cancelled = Error::Net("cancelled".into());
        for interruption in [foreground, cancelled] {
            let events = new_events();
            let mut waf = FakeWaf {
                interruption: Some(interruption),
                ..working()
            };
            let error = run(lease(&events, "tok"), &mut waf, "/").expect_err("interrupted");
            // The token was solved and posted once; the lease is neither failed nor completed,
            // so the host releases it without a cooldown.
            assert_eq!(waf.posted.len(), 1);
            assert!(matches!(events.borrow().as_slice(), [Event::Solve { .. }]));
            assert!(
                matches!(&error, Error::NeedsLogin(message) if message == "keep Ito open")
                    || matches!(&error, Error::Net(message) if message == "cancelled"),
                "{error:?}"
            );
        }
    }

    #[test]
    fn a_solve_error_returns_without_failing_or_completing_the_lease() {
        let events = new_events();
        let lease = FakeLease {
            events: Rc::clone(&events),
            token: Err(ProtectedError::new(ProtectedErrorCode::ForegroundRequired)),
        };
        let mut waf = working();
        let error = run(lease, &mut waf, "/").expect_err("solve failure propagates");
        assert!(matches!(error, Error::NeedsLogin(_)));
        assert_eq!(events.borrow().len(), 1);
        assert!(matches!(events.borrow()[0], Event::Solve { .. }));
        assert!(waf.posted.is_empty());
    }

    #[test]
    fn host_verification_errors_map_to_what_the_user_can_do() {
        let map = |code| map_protected(ProtectedError::new(code));
        assert!(matches!(
            map(ProtectedErrorCode::ForegroundRequired),
            Error::NeedsLogin(_)
        ));
        assert!(matches!(
            map(ProtectedErrorCode::InteractionDismissed),
            Error::NeedsLogin(_)
        ));
        assert!(matches!(
            map(ProtectedErrorCode::VerificationCooldown),
            Error::Server(_)
        ));
        assert!(matches!(
            map(ProtectedErrorCode::CapabilityUnavailable),
            Error::NeedsLogin(message) if message.contains("Update Ito")
        ));
        assert!(matches!(
            map(ProtectedErrorCode::SolveTimeout),
            Error::Net(_)
        ));
        assert!(matches!(map(ProtectedErrorCode::Cancelled), Error::Net(_)));
        assert!(matches!(
            map(ProtectedErrorCode::SolveFailed),
            Error::Host(_)
        ));
    }
}
