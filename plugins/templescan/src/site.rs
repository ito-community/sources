//! Where the source's pages and data come from.
//!
//! The source reads the site through one small interface, so everything built on it can be run
//! against recorded pages in native tests. [`Http`] is the real site: its requests go through the
//! host with the browser profile the site expects, and a request the site still challenges is
//! verified through the host's lease (see [`crate::verify`]) and sent once more.

use crate::dom;
use crate::transport::{self, Budget, Features, Landed, Resource};
use crate::verify::{self, LeaseOps, Pass, Waf};
use ito_rs::net_v3::{self, NetRequestV3, NetResponseV3};
use ito_rs::protected;
use ito_rs::verification::{self, Access, Generation, Lease};
use ito_rs::{Error, Result};
use scraper::Html;
use std::cell::RefCell;
use std::mem;

/// What the site answered to a request for a script or for data.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: String,
}

pub trait Site {
    /// The page at `path` of the site. A page the site does not have is its "404" page, which
    /// the page parsers recognise.
    fn page(path: &str) -> Result<Html>;

    /// The script at `path` of the site.
    fn script(path: &str) -> Result<Reply>;

    /// The site's answer to a data request for `path`, as its own scripts make it.
    fn reply(path: &str) -> Result<Reply>;
}

/// The host as one call uses it. The SDK implements it; tests script it.
pub trait Wire {
    type Lease: LeaseOps;

    /// The protected-source features the host advertises.
    fn features(&mut self) -> Result<Features>;

    /// Records the verification this call starts from, before its first request.
    fn observe(&mut self) -> Result<()>;

    fn send(&mut self, request: &NetRequestV3) -> Result<NetResponseV3>;

    /// Joins a verification made since [`Wire::observe`], or takes the lease to make one.
    fn acquire(&mut self) -> Result<Pass<Self::Lease>>;
}

/// The host as the SDK reaches it.
#[derive(Default)]
pub struct Sdk {
    observed: Option<Generation>,
}

impl Wire for Sdk {
    type Lease = Lease;

    fn features(&mut self) -> Result<Features> {
        protected::features()
            .map(|names| Features::advertised(&names))
            .map_err(transport::host_unsupported)
    }

    fn observe(&mut self) -> Result<()> {
        self.observed =
            verification::status(verify::SITE, verify::SCOPE).map_err(verify::map_protected)?;
        Ok(())
    }

    fn send(&mut self, request: &NetRequestV3) -> Result<NetResponseV3> {
        net_v3::fetch(request)
    }

    fn acquire(&mut self) -> Result<Pass<Lease>> {
        match verification::acquire(verify::SITE, verify::SCOPE, self.observed.as_ref())
            .map_err(verify::map_protected)?
        {
            Access::Verified(_) => Ok(Pass::Verified),
            Access::Lease(lease) => Ok(Pass::Lease(lease)),
            _ => Err(verify::unsupported()),
        }
    }
}

/// One user-visible call: its requests share one budget and at most one verification.
pub struct Session<W: Wire> {
    wire: W,
    features: Option<Features>,
    budget: Budget,
    verified: bool,
}

impl<W: Wire> Session<W> {
    pub fn new(wire: W) -> Self {
        Self {
            wire,
            features: None,
            budget: Budget::new(),
            verified: false,
        }
    }

    /// The host's features. The first use of a call also records the verification the call
    /// starts from, when the host can verify at all.
    fn features(&mut self) -> Result<Features> {
        if let Some(features) = self.features {
            return Ok(features);
        }
        let features = self.wire.features()?;
        if features.can_verify() {
            self.wire.observe()?;
        }
        self.features = Some(features);
        Ok(features)
    }

    /// One request of this call, within its budget, as the host answered it.
    fn transmit(
        &mut self,
        resource: Resource,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<NetResponseV3> {
        let features = self.features()?;
        let allowance = self.budget.grant(body.is_some())?;
        let request = transport::request(features, resource, path, body, allowance)?;
        let response = self.wire.send(&request)?;
        self.budget.spend(&response.meta)?;
        Ok(response)
    }

    /// One request of this call. The answer is the site's own or an error: whether it is the
    /// verification page is for the caller to decide.
    fn exchange(&mut self, resource: Resource, path: &str, body: Option<&[u8]>) -> Result<Landed> {
        transport::land(self.transmit(resource, path, body)?)
    }

    /// `path` of the site. A request the site challenges is verified once and sent again; one
    /// the site still challenges is an error for the user to act on, never another attempt.
    pub fn fetch(&mut self, resource: Resource, path: &str) -> Result<Reply> {
        let mut landed = self.exchange(resource, path, None)?;
        if landed.challenged {
            self.recover(path)?;
            landed = self.exchange(resource, path, None)?;
            if landed.challenged {
                return Err(verify::still_challenged());
            }
        }
        if (300..400).contains(&landed.status) {
            return Err(transport::redirected());
        }
        Ok(Reply {
            status: landed.status,
            body: String::from_utf8(landed.body)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
        })
    }

    /// Makes the verification the site asks for, for a request of `path`.
    fn recover(&mut self, path: &str) -> Result<()> {
        if !self.features()?.can_verify() {
            return Err(verify::unsupported());
        }
        if mem::replace(&mut self.verified, true) {
            return Err(verify::still_challenged());
        }
        match self.wire.acquire()? {
            Pass::Verified => Ok(()),
            Pass::Lease(lease) => verify::run(lease, self, path),
        }
    }
}

impl<W: Wire> Waf for Session<W> {
    fn page(&mut self, path: &str) -> Result<Landed> {
        self.exchange(Resource::Page, path, None)
    }

    fn script(&mut self, path: &str) -> Result<Landed> {
        self.exchange(Resource::Script, path, None)
    }

    fn verify(&mut self, body: &[u8]) -> Result<Option<Landed>> {
        let response = self.transmit(Resource::Data, verify::VERIFY_PATH, Some(body))?;
        if let Some(interruption) = transport::interruption(response.failure) {
            return Err(interruption);
        }
        Ok(transport::land(response).ok())
    }
}

/// The page a reply holds. The site's "404" page is a page like any other; every other
/// refusal is an error.
fn document(reply: Reply) -> Result<Html> {
    match reply.status {
        200..=299 | 404 => Ok(dom::parse(&reply.body)),
        429 => Err(Error::Server(
            "Temple Scan is limiting requests; try again in a moment".into(),
        )),
        status => Err(Error::Server(format!(
            "Temple Scan answered with HTTP {status}"
        ))),
    }
}

thread_local! {
    /// The call in progress. A plugin instance serves many calls, so each begins a new one.
    static SESSION: RefCell<Session<Sdk>> = RefCell::new(Session::new(Sdk::default()));
}

/// Starts a user-visible call: a fresh budget, and a verification allowed again.
pub fn begin_call() {
    SESSION.with_borrow_mut(|session| *session = Session::new(Sdk::default()));
}

/// The site, through the host.
pub struct Http;

impl Site for Http {
    fn page(path: &str) -> Result<Html> {
        document(SESSION.with_borrow_mut(|session| session.fetch(Resource::Page, path))?)
    }

    fn script(path: &str) -> Result<Reply> {
        SESSION.with_borrow_mut(|session| session.fetch(Resource::Script, path))
    }

    fn reply(path: &str) -> Result<Reply> {
        SESSION.with_borrow_mut(|session| session.fetch(Resource::Data, path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::Query;
    use crate::transport::tests::{ALL, response};
    use crate::verify::tests::{Event, Events, FakeLease, PAGE, SCRIPT, SCRIPT_PATH, lease};
    use ito_rs::net_v3::{FetchKindV3, NetFailureV3, RedirectV3};
    use ito_rs::protected::{ProtectedError, ProtectedErrorCode};
    use std::collections::VecDeque;
    use std::rc::Rc;

    const COMICS: &str = "https://templetoons.com/comics";
    const CHALLENGE: &str = "https://templetoons.com/challenge?redirect=%2Fcomics";
    const SCRIPT_URL: &str =
        "https://templetoons.com/_next/static/chunks/app/challenge/page-0a1b2c3d4e5f6071.js";
    const VERIFY_URL: &str = "https://templetoons.com/api/turnstile/verify";
    const HTML: &str = "<html><body><h1 id='series-title'>Fixture</h1></body></html>";

    /// A host that answers from a queue, records every request, and counts verification
    /// calls.
    struct Scripted {
        features: Features,
        answers: VecDeque<Result<NetResponseV3>>,
        sent: Rc<RefCell<Vec<NetRequestV3>>>,
        lease: Option<Pass<FakeLease>>,
        observed: Rc<RefCell<u32>>,
        refusal: Option<ProtectedError>,
        acquired: Rc<RefCell<u32>>,
    }

    struct Probes {
        sent: Rc<RefCell<Vec<NetRequestV3>>>,
        observed: Rc<RefCell<u32>>,
        acquired: Rc<RefCell<u32>>,
    }

    impl Probes {
        fn urls(&self) -> Vec<String> {
            self.sent
                .borrow()
                .iter()
                .map(|request| format!("{} {}", request.request.method, request.request.url))
                .collect()
        }
    }

    impl Wire for Scripted {
        type Lease = FakeLease;

        fn features(&mut self) -> Result<Features> {
            Ok(self.features)
        }

        fn observe(&mut self) -> Result<()> {
            *self.observed.borrow_mut() += 1;
            Ok(())
        }

        fn send(&mut self, request: &NetRequestV3) -> Result<NetResponseV3> {
            self.sent.borrow_mut().push(request.clone());
            self.answers
                .pop_front()
                .unwrap_or_else(|| Err(Error::Net("nothing scripted".into())))
        }

        fn acquire(&mut self) -> Result<Pass<FakeLease>> {
            *self.acquired.borrow_mut() += 1;
            if let Some(refusal) = self.refusal {
                return Err(verify::map_protected(refusal));
            }
            self.lease
                .take()
                .ok_or_else(|| Error::Host("no lease scripted".into()))
        }
    }

    fn host(
        features: Features,
        answers: Vec<NetResponseV3>,
        lease: Option<Pass<FakeLease>>,
    ) -> (Session<Scripted>, Probes) {
        let probes = Probes {
            sent: Rc::default(),
            observed: Rc::default(),
            acquired: Rc::default(),
        };
        let wire = Scripted {
            features,
            answers: answers.into_iter().map(Ok).collect(),
            sent: Rc::clone(&probes.sent),
            lease,
            observed: Rc::clone(&probes.observed),
            refusal: None,
            acquired: Rc::clone(&probes.acquired),
        };
        (Session::new(wire), probes)
    }

    /// The answers of a verification that the site accepts: the challenged request, the
    /// verification page, its script, and the answer.
    fn challenge_round(answer: NetResponseV3) -> Vec<NetResponseV3> {
        vec![
            response(200, CHALLENGE, PAGE),
            response(200, CHALLENGE, PAGE),
            response(200, SCRIPT_URL, SCRIPT),
            answer,
        ]
    }

    #[test]
    fn an_ordinary_request_is_one_profiled_request_and_never_verifies() {
        let (mut session, probes) = host(ALL, vec![response(200, COMICS, HTML)], None);
        let reply = session.fetch(Resource::Page, "/comics").expect("reply");
        assert_eq!((reply.status, reply.body.as_str()), (200, HTML));
        assert_eq!(probes.urls(), ["GET https://templetoons.com/comics"]);
        let sent = probes.sent.borrow();
        assert_eq!(sent[0].policy.fetch_kind, FetchKindV3::Document);
        assert_eq!(sent[0].policy.redirect, RedirectV3::FollowWithinSite);
        assert_eq!(*probes.observed.borrow(), 1);
        assert_eq!(*probes.acquired.borrow(), 0);
    }

    #[test]
    fn a_host_that_cannot_verify_is_never_asked_to_observe_one() {
        let features = Features {
            verification: false,
            ..ALL
        };
        let (mut session, probes) = host(features, vec![response(200, COMICS, HTML)], None);
        session.fetch(Resource::Page, "/comics").expect("reply");
        assert_eq!(*probes.observed.borrow(), 0);
    }

    #[test]
    fn a_host_without_profiles_still_sends_the_browser_headers() {
        let (mut session, probes) = host(
            Features::default(),
            vec![response(200, COMICS, HTML), response(200, COMICS, "{}")],
            None,
        );
        session.fetch(Resource::Page, "/comics").expect("reply");
        session
            .fetch(Resource::Data, "/api/search?q=ab")
            .expect("reply");
        let sent = probes.sent.borrow();
        assert_eq!(sent[0].request.headers["Sec-Fetch-Dest"], "document");
        assert_eq!(sent[0].policy.fetch_kind, FetchKindV3::None);
        assert_eq!(sent[1].request.headers["Sec-Fetch-Dest"], "empty");
        assert_eq!(sent[1].request.headers["Sec-Fetch-Mode"], "cors");
    }

    #[test]
    fn a_challenged_request_is_verified_once_then_sent_again() {
        let events = Events::default();
        let mut answers = challenge_round(response(200, VERIFY_URL, ""));
        answers.push(response(200, COMICS, HTML));
        let (mut session, probes) = host(ALL, answers, Some(Pass::Lease(lease(&events, "tok"))));
        let reply = session.fetch(Resource::Page, "/comics").expect("reply");
        assert_eq!(reply.body, HTML);
        assert_eq!(
            probes.urls(),
            [
                "GET https://templetoons.com/comics".to_owned(),
                "GET https://templetoons.com/challenge?redirect=%2Fcomics".to_owned(),
                format!("GET {SCRIPT_URL}"),
                format!("POST {VERIFY_URL}"),
                "GET https://templetoons.com/comics".to_owned(),
            ]
        );
        let sent = probes.sent.borrow();
        // The verification page is a document, its script a script, and the answer an xhr
        // that is sent once and not followed.
        assert_eq!(sent[1].policy.fetch_kind, FetchKindV3::Document);
        assert_eq!(sent[2].policy.fetch_kind, FetchKindV3::Script);
        assert_eq!(sent[3].policy.fetch_kind, FetchKindV3::Xhr);
        assert_eq!(sent[3].policy.redirect, RedirectV3::Refuse);
        assert_eq!(sent[3].policy.allowance.transmissions, 1);
        assert_eq!(
            sent[3].request.body.as_deref(),
            Some(&br#"{"token":"tok"}"#[..])
        );
        assert_eq!(*probes.acquired.borrow(), 1);
        assert!(matches!(
            events.borrow().as_slice(),
            [Event::Solve { .. }, Event::Complete { name, .. }] if name == "tt-challenge"
        ));
    }

    #[test]
    fn a_verification_another_call_made_only_needs_the_request_sent_again() {
        let (mut session, probes) = host(
            ALL,
            vec![response(200, CHALLENGE, PAGE), response(200, COMICS, HTML)],
            Some(Pass::Verified),
        );
        assert!(session.fetch(Resource::Page, "/comics").is_ok());
        assert_eq!(
            probes.urls(),
            [
                "GET https://templetoons.com/comics",
                "GET https://templetoons.com/comics"
            ]
        );
    }

    #[test]
    fn a_challenge_that_outlives_the_verification_is_an_error_not_another_attempt() {
        let events = Events::default();
        let mut answers = challenge_round(response(200, VERIFY_URL, ""));
        answers.push(response(200, CHALLENGE, PAGE));
        let (mut session, probes) = host(ALL, answers, Some(Pass::Lease(lease(&events, "tok"))));
        let error = session
            .fetch(Resource::Page, "/comics")
            .expect_err("still challenged");
        assert!(matches!(error, Error::NeedsLogin(_)));
        assert_eq!(probes.sent.borrow().len(), 5);
        assert_eq!(*probes.acquired.borrow(), 1);
    }

    #[test]
    fn a_call_verifies_at_most_once() {
        let events = Events::default();
        let mut answers = challenge_round(response(200, VERIFY_URL, ""));
        answers.push(response(200, COMICS, HTML));
        // The call's next request is challenged again.
        answers.push(response(200, CHALLENGE, PAGE));
        let (mut session, probes) = host(ALL, answers, Some(Pass::Lease(lease(&events, "tok"))));
        session.fetch(Resource::Page, "/comics").expect("first");
        let error = session
            .fetch(Resource::Script, "/_next/static/chunks/x.js")
            .expect_err("second challenge");
        assert!(matches!(error, Error::NeedsLogin(_)));
        assert_eq!(*probes.acquired.borrow(), 1);
        assert_eq!(probes.sent.borrow().len(), 6);
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| matches!(event, Event::Complete { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn a_rejected_verification_is_a_clear_error_and_nothing_is_retried() {
        let events = Events::default();
        let (mut session, probes) = host(
            ALL,
            challenge_round(response(403, VERIFY_URL, "Forbidden")),
            Some(Pass::Lease(lease(&events, "tok"))),
        );
        let error = session
            .fetch(Resource::Page, "/comics")
            .expect_err("rejected");
        assert!(
            matches!(&error, Error::Server(message) if message.contains("refused its verification")),
            "{error:?}"
        );
        // The original request is not sent again, and the answer is posted once.
        let urls = probes.urls();
        assert_eq!(urls.len(), 4);
        assert_eq!(urls.iter().filter(|url| url.starts_with("POST")).count(), 1);
        assert_eq!(
            events.borrow().last(),
            Some(&Event::Fail("verify_rejected"))
        );
    }

    #[test]
    fn a_failing_site_is_a_temporary_error_and_the_answer_is_still_posted_once() {
        let events = Events::default();
        let (mut session, probes) = host(
            ALL,
            challenge_round(response(502, VERIFY_URL, "")),
            Some(Pass::Lease(lease(&events, "tok"))),
        );
        let error = session
            .fetch(Resource::Page, "/comics")
            .expect_err("unavailable");
        assert!(matches!(error, Error::Net(_)));
        assert_eq!(probes.sent.borrow().len(), 4);
        assert_eq!(
            events.borrow().last(),
            Some(&Event::Fail("verify_transport_failed"))
        );
    }

    #[test]
    fn an_answer_interrupted_after_the_token_was_solved_does_not_cool_the_verification_down() {
        let cases = [
            (NetFailureV3::ForegroundRequired, "Keep Ito open"),
            (NetFailureV3::Cancelled, "cancelled"),
        ];
        for (failure, hint) in cases {
            let events = Events::default();
            let mut interrupted = response(0, "", "");
            interrupted.failure = Some(failure);
            let (mut session, probes) = host(
                ALL,
                challenge_round(interrupted),
                Some(Pass::Lease(lease(&events, "tok"))),
            );
            let error = session
                .fetch(Resource::Page, "/comics")
                .expect_err("interrupted");
            match (failure, &error) {
                (NetFailureV3::ForegroundRequired, Error::NeedsLogin(message)) => {
                    assert!(message.contains(hint), "{message}");
                }
                (NetFailureV3::Cancelled, Error::Net(message)) => {
                    assert!(message.contains(hint), "{message}");
                }
                _ => panic!("unexpected error for {failure:?}: {error:?}"),
            }
            // The answer was posted once; the lease is neither failed nor completed, and the
            // original request is not sent again.
            assert_eq!(probes.sent.borrow().len(), 4);
            assert!(matches!(events.borrow().as_slice(), [Event::Solve { .. }]));
        }
    }

    #[test]
    fn features_the_host_lacks_turn_a_challenge_into_the_update_error() {
        let missing = [
            Features {
                verification: false,
                ..ALL
            },
            Features {
                cookie_query: false,
                ..ALL
            },
            Features::default(),
        ];
        for features in missing {
            let (mut session, probes) = host(features, vec![response(200, CHALLENGE, PAGE)], None);
            let error = session
                .fetch(Resource::Page, "/comics")
                .expect_err("cannot verify");
            assert!(
                matches!(&error, Error::NeedsLogin(message) if message.contains("Update Ito")),
                "{error:?}"
            );
            assert_eq!(probes.sent.borrow().len(), 1);
            assert_eq!(*probes.acquired.borrow(), 0);
        }
    }

    #[test]
    fn a_host_that_wants_the_app_in_front_is_an_error_not_a_loop() {
        let (mut session, probes) = host(ALL, vec![response(200, CHALLENGE, PAGE)], None);
        session.wire.refusal = Some(ProtectedError::new(ProtectedErrorCode::ForegroundRequired));
        let error = session
            .fetch(Resource::Page, "/comics")
            .expect_err("foreground");
        assert!(matches!(error, Error::NeedsLogin(_)));
        assert_eq!(probes.sent.borrow().len(), 1);
        assert_eq!(*probes.acquired.borrow(), 1);
    }

    #[test]
    fn an_answer_from_another_site_is_refused_before_any_verification() {
        let (mut session, probes) = host(
            ALL,
            vec![response(200, "https://ads.example/landing", HTML)],
            None,
        );
        let error = session
            .fetch(Resource::Page, "/comics")
            .expect_err("off site");
        assert!(matches!(error, Error::Host(_)));
        assert_eq!(*probes.acquired.borrow(), 0);
    }

    #[test]
    fn a_redirect_that_was_not_followed_is_an_error_unless_it_leads_to_the_verification_page() {
        let mut elsewhere = response(302, COMICS, "");
        elsewhere
            .headers
            .insert("Location".into(), "https://ads.example/x".into());
        let (mut session, _) = host(ALL, vec![elsewhere], None);
        assert!(matches!(
            session.fetch(Resource::Page, "/comics"),
            Err(Error::Host(_))
        ));

        let mut to_challenge = response(307, COMICS, "");
        to_challenge
            .headers
            .insert("location".into(), "/challenge?redirect=%2Fcomics".into());
        let (mut session, probes) = host(
            ALL,
            vec![to_challenge, response(200, COMICS, HTML)],
            Some(Pass::Verified),
        );
        assert!(session.fetch(Resource::Page, "/comics").is_ok());
        assert_eq!(probes.sent.borrow().len(), 2);
    }

    #[test]
    fn a_call_cannot_spend_more_than_its_budget() {
        let costing = |transmissions| {
            let mut answer = response(200, COMICS, "{}");
            answer.meta.transmissions = transmissions;
            answer
        };
        // 3 + 3 + 3 + 1 of the call's 10 transmissions.
        let (mut session, probes) = host(
            ALL,
            vec![costing(3), costing(3), costing(3), costing(1), costing(1)],
            None,
        );
        for _ in 0..4 {
            session
                .fetch(Resource::Data, "/api/x")
                .expect("within budget");
        }
        let error = session
            .fetch(Resource::Data, "/api/x")
            .expect_err("budget spent");
        assert!(matches!(error, Error::Net(_)));
        // The spent budget stops the request before it is sent.
        assert_eq!(probes.sent.borrow().len(), 4);
    }

    #[test]
    fn the_site_is_a_page_when_it_answers_one_or_says_404() {
        let reply = |status| Reply {
            status,
            body: HTML.to_owned(),
        };
        let page = document(reply(200)).expect("page");
        assert!(page.first("h1#series-title").expect("query").is_some());
        assert!(document(reply(404)).is_ok());
        assert!(matches!(document(reply(429)), Err(Error::Server(_))));
        for status in [301, 401, 403, 500, 503] {
            assert!(
                matches!(document(reply(status)), Err(Error::Server(_))),
                "{status}"
            );
        }
    }

    #[test]
    fn a_script_is_found_by_the_challenge_page_the_site_names() {
        // The verification flow asks for exactly the script the page names.
        let events = Events::default();
        let (mut session, probes) = host(
            ALL,
            {
                let mut answers = challenge_round(response(200, VERIFY_URL, ""));
                answers.push(response(200, COMICS, HTML));
                answers
            },
            Some(Pass::Lease(lease(&events, "tok"))),
        );
        session.fetch(Resource::Page, "/comics").expect("reply");
        assert_eq!(
            probes.sent.borrow()[2].request.url,
            format!("https://templetoons.com{SCRIPT_PATH}")
        );
    }
}
