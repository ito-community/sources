//! How Temple Scan requests are sent through the host.
//!
//! The site answers a page or script request that does not look like a browser's with a redirect
//! to its verification page. The host builds those browser headers for a request profile when it
//! advertises `request_profile_v1`; otherwise the same headers are sent explicitly, which the
//! host passes on unchanged. Pacing is applied only when the host advertises it.

use crate::links::{HOME_URL, ORIGIN};
use crate::url;
use ito_rs::net::NetRequest;
use ito_rs::net_v3::{
    AllowanceV3, FetchKindV3, MetaV3, NetFailureV3, NetRequestV3, NetResponseV3, PacingV3,
    RedirectV3, ReferrerPolicyV3, RequestPolicyV3,
};
use ito_rs::protected::{self, ProtectedError};
use ito_rs::{Error, Result};
use std::collections::HashMap;

const HOST: &str = "templecomic.com";
const MAX_REDIRECTS: u8 = 3;
/// Admission window of the host's pacing; the permits below are per window.
const WINDOW_MS: u32 = 1_000;
/// A small gap between transmissions, so a burst never lands in one instant.
const MIN_GAP_MS: u32 = 100;
/// The longest a request may queue for admission before the host gives up on it.
const MAX_QUEUE_WAIT_MS: u32 = 30_000;
/// Pages are the site's heaviest requests.
const PAGE_PERMITS: u32 = 2;
/// Scripts and search answers are small.
const LIGHT_PERMITS: u32 = 4;

/// What one user-visible call may spend across every request it makes.
const BUDGET: AllowanceV3 = AllowanceV3 {
    transmissions: 10,
    rate_limit_retries: 2,
    challenge_recoveries: 1,
};
/// What one reading request may spend; the budget clamps it further.
const READ_ALLOWANCE: AllowanceV3 = AllowanceV3 {
    transmissions: 3,
    rate_limit_retries: 2,
    challenge_recoveries: 1,
};
/// The verification answer is sent once: the token it carries is single use.
const VERIFY_ALLOWANCE: AllowanceV3 = AllowanceV3 {
    transmissions: 1,
    rate_limit_retries: 0,
    challenge_recoveries: 0,
};

const ACCEPT_DOCUMENT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

const UPDATE_ITO: &str = "Temple Scan needs a newer version of Ito. Update Ito and try again.";
const OFF_SITE: &str = "Temple Scan sent the request to another address; try again";
const REDIRECTED: &str = "Temple Scan redirected the request somewhere unexpected; try again";
const BUDGET_SPENT: &str = "Temple Scan's request limit for this action was reached; try again";
const FOREGROUND: &str =
    "Temple Scan can only be reached while Ito is open. Keep Ito open and try again.";

/// What a request fetches, which decides the browser profile and pacing it is sent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    /// A page of the site, as a navigation.
    Page,
    /// A script of the site's build.
    Script,
    /// A data answer of the site's own endpoints, as its scripts request them.
    Data,
}

impl Resource {
    fn kind(self) -> FetchKindV3 {
        match self {
            Self::Page => FetchKindV3::Document,
            Self::Script => FetchKindV3::Script,
            Self::Data => FetchKindV3::Xhr,
        }
    }

    fn permits(self) -> u32 {
        match self {
            Self::Page => PAGE_PERMITS,
            Self::Script | Self::Data => LIGHT_PERMITS,
        }
    }

    /// The headers a browser sends for this kind of request to the site's own pages.
    fn browser_headers(self) -> [(&'static str, &'static str); 5] {
        let (accept, dest, mode) = match self {
            Self::Page => (ACCEPT_DOCUMENT, "document", "navigate"),
            Self::Script => ("*/*", "script", "no-cors"),
            Self::Data => ("*/*", "empty", "cors"),
        };
        [
            ("Accept", accept),
            ("Sec-Fetch-Dest", dest),
            ("Sec-Fetch-Mode", mode),
            ("Sec-Fetch-Site", "same-origin"),
            ("Referer", HOME_URL),
        ]
    }
}

/// The host features Temple Scan uses. A missing feature disables only what it enforces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    pub pacing: bool,
    pub profile: bool,
    pub cookie_query: bool,
    pub verification: bool,
}

impl Features {
    pub fn advertised(names: &[String]) -> Self {
        let has = |name: &str| names.iter().any(|feature| feature == name);
        Self {
            pacing: has(protected::features::PACING_V1),
            profile: has(protected::features::REQUEST_PROFILE_V1),
            cookie_query: has(protected::features::COOKIE_QUERY_V1),
            verification: has(protected::features::VERIFICATION_V1),
        }
    }

    /// Whether the host can run the site's verification and confirm the cookie it sets.
    pub fn can_verify(self) -> bool {
        self.verification && self.cookie_query
    }
}

/// The request for `path` of the site. A body makes it the verification answer: a POST that is
/// sent once and never followed to another address.
pub fn request(
    features: Features,
    resource: Resource,
    path: &str,
    body: Option<&[u8]>,
    allowance: AllowanceV3,
) -> Result<NetRequestV3> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(Error::Host(
            "Temple Scan request was not a site path".into(),
        ));
    }
    let mut headers = HashMap::new();
    if !features.profile {
        for (name, value) in resource.browser_headers() {
            headers.insert(name.to_owned(), value.to_owned());
        }
        if body.is_some() {
            headers.insert("Origin".to_owned(), ORIGIN.to_owned());
        }
    }
    if body.is_some() {
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    }
    let method = if body.is_some() { "POST" } else { "GET" };
    Ok(NetRequestV3::new(
        NetRequest {
            url: format!("{ORIGIN}{path}"),
            method: method.to_owned(),
            headers,
            body: body.map(<[u8]>::to_vec),
        },
        policy(features, resource, body.is_some(), allowance),
    ))
}

fn policy(
    features: Features,
    resource: Resource,
    answer: bool,
    allowance: AllowanceV3,
) -> RequestPolicyV3 {
    let redirect = if answer {
        RedirectV3::Refuse
    } else {
        RedirectV3::FollowWithinSite
    };
    let mut policy = RequestPolicyV3::new(redirect, MAX_REDIRECTS, allowance);
    if features.pacing {
        policy.pacing = Some(PacingV3 {
            permits: resource.permits(),
            window_ms: WINDOW_MS,
            min_gap_ms: MIN_GAP_MS,
            jitter_ms: 0,
            max_queue_wait_ms: MAX_QUEUE_WAIT_MS,
        });
    }
    if features.profile {
        policy.fetch_kind = resource.kind();
        policy.initiator = Some(HOME_URL.to_owned());
        policy.referrer_policy = ReferrerPolicyV3::OriginOnly;
    }
    policy
}

/// What one call may still spend. Every request is granted at most what is left, and what the
/// host reports it used is taken off.
#[derive(Debug)]
pub struct Budget {
    remaining: AllowanceV3,
}

impl Budget {
    pub fn new() -> Self {
        Self { remaining: BUDGET }
    }

    /// The allowance for one reading request, or the verification answer.
    pub fn grant(&self, answer: bool) -> Result<AllowanceV3> {
        if self.remaining.transmissions == 0 {
            return Err(Error::Net(BUDGET_SPENT.into()));
        }
        let wanted = if answer {
            VERIFY_ALLOWANCE
        } else {
            READ_ALLOWANCE
        };
        Ok(AllowanceV3 {
            transmissions: wanted.transmissions.min(self.remaining.transmissions),
            rate_limit_retries: wanted
                .rate_limit_retries
                .min(self.remaining.rate_limit_retries),
            challenge_recoveries: wanted
                .challenge_recoveries
                .min(self.remaining.challenge_recoveries),
        })
    }

    /// Takes off what the host reports a request used. Metadata that claims more than was left
    /// is a host contract violation.
    pub fn spend(&mut self, meta: &MetaV3) -> Result<()> {
        let left = &mut self.remaining;
        if meta.transmissions > left.transmissions
            || meta.rate_limit_retries_used > left.rate_limit_retries
            || meta.challenge_recoveries_used > left.challenge_recoveries
        {
            return Err(Error::Host(
                "Temple Scan's request accounting was invalid".into(),
            ));
        }
        left.transmissions -= meta.transmissions;
        left.rate_limit_retries -= meta.rate_limit_retries_used;
        left.challenge_recoveries -= meta.challenge_recoveries_used;
        Ok(())
    }
}

/// A response that came from the site.
#[derive(Debug, PartialEq, Eq)]
pub struct Landed {
    pub status: u16,
    pub body: Vec<u8>,
    /// Whether the request ended at the site's verification page, or was sent to it by a
    /// redirect that was not followed.
    pub challenged: bool,
}

/// Judges a host response: a failure the host reports or an answer from anywhere but the site
/// is an error; anything else is the site's answer.
pub fn land(response: NetResponseV3) -> Result<Landed> {
    if let Some(failure) = response.failure {
        return Err(failed(failure));
    }
    let Some(landed_on) = url::parse_absolute(&response.final_url) else {
        return Err(Error::Net("Temple Scan's response had no address".into()));
    };
    if !landed_on.https || landed_on.host != HOST || landed_on.port.is_some_and(|port| port != 443)
    {
        return Err(Error::Host(OFF_SITE.into()));
    }
    let status = u16::try_from(response.status)
        .map_err(|_| Error::Host("Temple Scan answered with an invalid status".into()))?;
    let redirected =
        (300..400).contains(&status) && location(&response.headers).is_some_and(is_challenge_path);
    Ok(Landed {
        status,
        challenged: is_challenge_path(landed_on.path) || redirected,
        body: response.body,
    })
}

/// The path a `Location` header names when it stays on the site; `None` for another address.
fn location(headers: &HashMap<String, String>) -> Option<&str> {
    let value = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("location"))?
        .1
        .trim();
    let path = if value.starts_with('/') && !value.starts_with("//") {
        value
    } else {
        let parsed = url::parse_absolute(value)?;
        if !parsed.https || parsed.host != HOST || parsed.port.is_some_and(|port| port != 443) {
            return None;
        }
        parsed.path
    };
    path.split(['?', '#']).next()
}

fn is_challenge_path(path: &str) -> bool {
    path == "/challenge" || path.starts_with("/challenge/")
}

/// The error for a redirect that was not followed and does not lead to the verification page.
pub fn redirected() -> Error {
    Error::Host(REDIRECTED.into())
}

fn failed(failure: NetFailureV3) -> Error {
    match failure {
        NetFailureV3::Cancelled => Error::Net("Temple Scan's request was cancelled".into()),
        NetFailureV3::TimedOut | NetFailureV3::QueueDeadline => {
            Error::Net("Temple Scan took too long to answer; try again".into())
        }
        NetFailureV3::RedirectRefused => Error::Host(OFF_SITE.into()),
        NetFailureV3::BudgetExhausted => Error::Net(BUDGET_SPENT.into()),
        NetFailureV3::ForegroundRequired => Error::NeedsLogin(FOREGROUND.into()),
        NetFailureV3::PacingUnavailable | NetFailureV3::AdmissionRefused => {
            Error::Host(UPDATE_ITO.into())
        }
        _ => Error::Net("Temple Scan could not be reached".into()),
    }
}

/// The error for a request the host ended before the site could answer it: the call was
/// cancelled, or Ito is not in the foreground. Such a request says nothing about the site.
pub fn interruption(failure: Option<NetFailureV3>) -> Option<Error> {
    match failure {
        Some(failure @ (NetFailureV3::Cancelled | NetFailureV3::ForegroundRequired)) => {
            Some(failed(failure))
        }
        _ => None,
    }
}

/// The error for a host that has no protected-source services.
pub fn host_unsupported(error: ProtectedError) -> Error {
    use ito_rs::protected::ProtectedErrorCode as Code;
    match error.code() {
        Code::CapabilityUnavailable | Code::UnsupportedVersion | Code::UnsupportedOperation => {
            Error::Host(UPDATE_ITO.into())
        }
        _ => Error::Host("Temple Scan could not use Ito's request services".into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const ALL: Features = Features {
        pacing: true,
        profile: true,
        cookie_query: true,
        verification: true,
    };

    pub(crate) fn response(status: i32, final_url: &str, body: &str) -> NetResponseV3 {
        NetResponseV3 {
            status,
            headers: HashMap::new(),
            body: body.as_bytes().to_vec(),
            final_url: final_url.to_owned(),
            meta: MetaV3 {
                transmissions: 1,
                rate_limit_retries_used: 0,
                challenge_recoveries_used: 0,
                redirects: 0,
                queue_wait_ms: 0,
            },
            failure: None,
        }
    }

    fn build(features: Features, resource: Resource, body: Option<&[u8]>) -> NetRequestV3 {
        request(features, resource, "/comics", body, READ_ALLOWANCE).expect("site path")
    }

    #[test]
    fn features_are_read_from_the_advertised_names() {
        let names: Vec<String> = ["request_profile_v1", "pacing_v1", "something_else"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            Features::advertised(&names),
            Features {
                pacing: true,
                profile: true,
                cookie_query: false,
                verification: false
            }
        );
        assert_eq!(Features::advertised(&[]), Features::default());
        assert!(ALL.can_verify());
        // Verification confirms its cookie through the cookie query; one without the other
        // cannot complete.
        assert!(
            !Features {
                cookie_query: false,
                ..ALL
            }
            .can_verify()
        );
        assert!(
            !Features {
                verification: false,
                ..ALL
            }
            .can_verify()
        );
    }

    #[test]
    fn a_profiling_host_gets_the_profile_and_no_explicit_browser_headers() {
        let pages = build(ALL, Resource::Page, None);
        assert_eq!(pages.request.method, "GET");
        assert_eq!(pages.request.url, "https://templecomic.com/comics");
        assert!(pages.request.headers.is_empty());
        assert_eq!(pages.policy.fetch_kind, FetchKindV3::Document);
        assert_eq!(pages.policy.initiator.as_deref(), Some(HOME_URL));
        assert_eq!(pages.policy.referrer_policy, ReferrerPolicyV3::OriginOnly);
        assert_eq!(pages.policy.redirect, RedirectV3::FollowWithinSite);
        assert_eq!(
            build(ALL, Resource::Script, None).policy.fetch_kind,
            FetchKindV3::Script
        );
        assert_eq!(
            build(ALL, Resource::Data, None).policy.fetch_kind,
            FetchKindV3::Xhr
        );
    }

    #[test]
    fn a_host_without_profiles_gets_the_four_required_headers_explicitly() {
        let headers = |resource| build(Features::default(), resource, None).request.headers;
        let page = headers(Resource::Page);
        assert!(page["Accept"].starts_with("text/html"));
        assert_eq!(page["Sec-Fetch-Dest"], "document");
        assert_eq!(page["Sec-Fetch-Mode"], "navigate");
        assert_eq!(page["Sec-Fetch-Site"], "same-origin");
        assert_eq!(page["Referer"], HOME_URL);
        let script = headers(Resource::Script);
        assert_eq!(script["Accept"], "*/*");
        assert_eq!(script["Sec-Fetch-Dest"], "script");
        assert_eq!(script["Sec-Fetch-Mode"], "no-cors");
        assert_eq!(script["Sec-Fetch-Site"], "same-origin");
        let data = headers(Resource::Data);
        assert_eq!(data["Accept"], "*/*");
        assert_eq!(data["Sec-Fetch-Dest"], "empty");
        assert_eq!(data["Sec-Fetch-Mode"], "cors");
        assert_eq!(data["Sec-Fetch-Site"], "same-origin");
        // Without the profile, no profile fields are sent either.
        let policy = build(Features::default(), Resource::Page, None).policy;
        assert_eq!(policy.fetch_kind, FetchKindV3::None);
        assert_eq!(policy.initiator, None);
        assert_eq!(policy.referrer_policy, ReferrerPolicyV3::BrowserDefault);
    }

    #[test]
    fn pacing_is_sent_only_when_advertised_and_pages_are_paced_tighter() {
        assert_eq!(
            build(Features::default(), Resource::Page, None)
                .policy
                .pacing,
            None
        );
        let pacing = |resource| {
            build(ALL, resource, None)
                .policy
                .pacing
                .expect("pacing advertised")
        };
        assert_eq!(pacing(Resource::Page).permits, 2);
        assert_eq!(pacing(Resource::Script).permits, 4);
        assert_eq!(pacing(Resource::Data).permits, 4);
        let page = pacing(Resource::Page);
        assert_eq!(
            (page.window_ms, page.min_gap_ms, page.max_queue_wait_ms),
            (1_000, MIN_GAP_MS, MAX_QUEUE_WAIT_MS)
        );
        // Pacing and the profile are independent features.
        let paced_only = Features {
            profile: false,
            ..ALL
        };
        let request = build(paced_only, Resource::Page, None);
        assert!(request.policy.pacing.is_some());
        assert_eq!(request.policy.fetch_kind, FetchKindV3::None);
        assert!(request.request.headers.contains_key("Sec-Fetch-Dest"));
    }

    #[test]
    fn the_verification_answer_is_a_single_unfollowed_post() {
        let body = br#"{"token":"x"}"#;
        for features in [ALL, Features::default()] {
            let post = request(
                features,
                Resource::Data,
                "/api/turnstile/verify",
                Some(body),
                VERIFY_ALLOWANCE,
            )
            .expect("site path");
            assert_eq!(post.request.method, "POST");
            assert_eq!(post.request.body.as_deref(), Some(&body[..]));
            assert_eq!(post.request.headers["Content-Type"], "application/json");
            assert_eq!(post.policy.redirect, RedirectV3::Refuse);
            assert_eq!(post.policy.allowance, VERIFY_ALLOWANCE);
        }
        let explicit = request(
            Features::default(),
            Resource::Data,
            "/api/turnstile/verify",
            Some(body),
            VERIFY_ALLOWANCE,
        )
        .expect("site path");
        assert_eq!(explicit.request.headers["Origin"], ORIGIN);
        assert_eq!(explicit.request.headers["Sec-Fetch-Mode"], "cors");
    }

    #[test]
    fn only_site_paths_are_requested() {
        for path in [
            "https://evil.example/",
            "//evil.example/",
            "comics",
            "@evil.example/",
        ] {
            assert!(
                request(ALL, Resource::Page, path, None, READ_ALLOWANCE).is_err(),
                "{path}"
            );
        }
    }

    #[test]
    fn the_budget_grants_what_is_left_and_refuses_when_spent() {
        let mut budget = Budget::new();
        assert_eq!(budget.grant(false).expect("grant"), READ_ALLOWANCE);
        assert_eq!(budget.grant(true).expect("grant"), VERIFY_ALLOWANCE);
        let meta = |transmissions, retries, recoveries| MetaV3 {
            transmissions,
            rate_limit_retries_used: retries,
            challenge_recoveries_used: recoveries,
            redirects: 0,
            queue_wait_ms: 0,
        };
        budget.spend(&meta(3, 2, 1)).expect("spend");
        let grant = budget.grant(false).expect("grant");
        assert_eq!(
            (
                grant.transmissions,
                grant.rate_limit_retries,
                grant.challenge_recoveries
            ),
            (3, 0, 0)
        );
        budget.spend(&meta(3, 0, 0)).expect("spend");
        budget.spend(&meta(3, 0, 0)).expect("spend");
        assert_eq!(budget.grant(false).expect("grant").transmissions, 1);
        budget.spend(&meta(1, 0, 0)).expect("spend");
        assert!(matches!(budget.grant(false), Err(Error::Net(_))));
        assert!(matches!(budget.grant(true), Err(Error::Net(_))));
    }

    #[test]
    fn a_host_that_reports_more_than_it_was_granted_is_refused() {
        let mut budget = Budget::new();
        let over = MetaV3 {
            transmissions: 11,
            rate_limit_retries_used: 0,
            challenge_recoveries_used: 0,
            redirects: 0,
            queue_wait_ms: 0,
        };
        assert!(matches!(budget.spend(&over), Err(Error::Host(_))));
        // Nothing was taken off by the refused report.
        assert_eq!(budget.remaining, BUDGET);
    }

    #[test]
    fn the_verification_page_is_told_by_its_final_path_or_an_unfollowed_redirect() {
        let landed = |final_url: &str| land(response(200, final_url, "")).expect("landed");
        assert!(landed("https://templecomic.com/challenge?redirect=%2Fcomics").challenged);
        assert!(landed("https://templecomic.com/challenge").challenged);
        assert!(landed("https://templecomic.com/challenge/x").challenged);
        assert!(!landed("https://templecomic.com/comics").challenged);
        assert!(!landed("https://templecomic.com/challenger-deep").challenged);
        assert!(!landed("https://templecomic.com/comic/challenge").challenged);

        let mut unfollowed = response(307, "https://templecomic.com/comics", "");
        unfollowed
            .headers
            .insert("location".into(), "/challenge?redirect=%2Fcomics".into());
        assert!(land(unfollowed).expect("landed").challenged);
        let mut absolute = response(307, "https://templecomic.com/comics", "");
        absolute.headers.insert(
            "Location".into(),
            "https://templecomic.com/challenge?redirect=%2F".into(),
        );
        assert!(land(absolute).expect("landed").challenged);
        let mut elsewhere = response(307, "https://templecomic.com/comics", "");
        elsewhere
            .headers
            .insert("Location".into(), "https://ads.example/challenge".into());
        assert!(!land(elsewhere).expect("landed").challenged);
        let mut other = response(302, "https://templecomic.com/comics", "");
        other
            .headers
            .insert("Location".into(), "/comics?x=1".into());
        assert!(!land(other).expect("landed").challenged);
        // A Location header only counts on a redirect.
        let mut ok = response(200, "https://templecomic.com/comics", "");
        ok.headers.insert("Location".into(), "/challenge".into());
        assert!(!land(ok).expect("landed").challenged);
    }

    #[test]
    fn an_answer_from_anywhere_but_the_site_is_an_error_not_content() {
        for final_url in [
            "https://ads.example/landing",
            "https://templecomic.com.evil.example/",
            "https://www.templecomic.com/",
            "http://templecomic.com/",
            "https://templecomic.com:8443/",
            "https://templetoons.com/",
        ] {
            assert!(
                matches!(land(response(200, final_url, "ad")), Err(Error::Host(_))),
                "{final_url}"
            );
        }
        assert!(land(response(200, "https://templecomic.com:443/x", "")).is_ok());
        assert!(matches!(
            land(response(200, "about:blank", "")),
            Err(Error::Net(_))
        ));
    }

    #[test]
    fn host_failures_become_typed_errors() {
        let failure = |failure| {
            let mut failed = response(0, "", "");
            failed.failure = Some(failure);
            land(failed).expect_err("failure")
        };
        assert!(matches!(failure(NetFailureV3::Network), Error::Net(_)));
        assert!(matches!(failure(NetFailureV3::TimedOut), Error::Net(_)));
        assert!(matches!(
            failure(NetFailureV3::QueueDeadline),
            Error::Net(_)
        ));
        assert!(matches!(
            failure(NetFailureV3::RedirectRefused),
            Error::Host(message) if message == OFF_SITE
        ));
        assert!(matches!(
            failure(NetFailureV3::ForegroundRequired),
            Error::NeedsLogin(_)
        ));
        assert!(matches!(
            failure(NetFailureV3::PacingUnavailable),
            Error::Host(message) if message == UPDATE_ITO
        ));
    }

    #[test]
    fn a_status_outside_the_http_range_is_refused() {
        assert!(land(response(-1, "https://templecomic.com/", "")).is_err());
        assert!(land(response(70_000, "https://templecomic.com/", "")).is_err());
    }
}
