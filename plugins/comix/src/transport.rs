//! Host request policy for Comix traffic. Pacing and request profiles are optimisations:
//! each is sent only when the host advertises the feature that enforces it.

use crate::{BASE_URL, HOME_URL};
use crate::bootstrap::approved;
use crate::key;
use ito_rs::Result;
use ito_rs::net::NetResponse;
use ito_rs::net_v3::{
    AllowanceV3, FetchKindV3, NetResponseV3, PacingV3, RedirectV3, ReferrerPolicyV3,
    RequestPolicyV3,
};
use ito_rs::protected;
use url::Url;

/// Cookie that proves the Cloudflare/WAF verification passed for this host.
pub(crate) const WAF_PASS: &str = "waf_pass";
const MAX_REDIRECTS: u8 = 3;
const SITE_PERMITS: u32 = 2;
const SITE_WINDOW_MS: u32 = 1_000;
const WALK_MIN_GAP_MS: u32 = 2_500;
const WALK_JITTER_MS: u32 = 2_500;
const MAX_QUEUE_WAIT_MS: u32 = 30_000;

/// Host features Comix may use. A missing feature disables only its optimisation.
#[derive(Clone, Copy)]
pub(crate) struct Features {
    pub(crate) pacing: bool,
    pub(crate) profile: bool,
    pub(crate) cookie_query: bool,
    pub(crate) verification: bool,
    pub(crate) js_runtime: bool,
}

impl Features {
    pub(crate) fn detect() -> Result<Self> {
        let advertised = protected::features()
            .map_err(|error| key::protected_error(key::ProtectedStage::Capabilities, error))?;
        let has = |name: &str| advertised.iter().any(|feature| feature == name);
        Ok(Self {
            pacing: has(protected::features::PACING_V1),
            profile: has(protected::features::REQUEST_PROFILE_V1),
            cookie_query: has(protected::features::COOKIE_QUERY_V1),
            verification: has(protected::features::VERIFICATION_V1),
            js_runtime: has(ito_rs::script::JS_RUNTIME_V1),
        })
    }
}

/// Spacing class of one request. Only the chapter walk without a verified pass is spaced.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace {
    Site,
    Walk,
    Asset,
}

impl Pace {
    pub(crate) fn for_url(url: &str) -> Self {
        if Url::parse(url)
            .is_ok_and(|url| matches!(url.path().split('/').nth(1), Some("images" | "assets")))
        {
            Self::Asset
        } else {
            Self::Site
        }
    }
}

/// Chapter pages are spaced until the host records a verified pass. Without cookie queries the
/// pass state is unknown, so the walk is not spaced.
pub(crate) fn chapter_page_pace(features: Features) -> Result<Pace> {
    if !features.cookie_query {
        return Ok(Pace::Site);
    }
    let passed = ito_rs::cookies::contains(BASE_URL, WAF_PASS)
        .map_err(|error| key::protected_error(key::ProtectedStage::CookieState, error))?;
    Ok(if passed { Pace::Site } else { Pace::Walk })
}

/// Builds the host policy for one request. Pacing is applied only when advertised; the request
/// profile is applied only when advertised, so an unadvertised host never refuses the request.
pub(crate) fn policy(
    features: Features,
    kind: FetchKindV3,
    allowance: AllowanceV3,
    pace: Pace,
) -> RequestPolicyV3 {
    let mut request_policy =
        RequestPolicyV3::new(RedirectV3::FollowWithinSite, MAX_REDIRECTS, allowance);
    if features.pacing {
        let (min_gap_ms, jitter_ms) = match pace {
            Pace::Site => (0, 0),
            Pace::Walk => (WALK_MIN_GAP_MS, WALK_JITTER_MS),
            Pace::Asset => (0, 0),
        };
        request_policy.pacing = Some(PacingV3 {
            permits: if pace == Pace::Asset { 5 } else { SITE_PERMITS },
            window_ms: SITE_WINDOW_MS,
            min_gap_ms,
            jitter_ms,
            max_queue_wait_ms: MAX_QUEUE_WAIT_MS,
        });
    }
    if features.profile {
        request_policy.fetch_kind = kind;
        request_policy.initiator = Some(HOME_URL.into());
        request_policy.referrer_policy = ReferrerPolicyV3::OriginOnly;
    }
    request_policy
}

/// Converts a host response into a plugin response, refusing host failures and foreign origins.
pub(crate) fn checked(response: NetResponseV3) -> Result<NetResponse> {
    if response.failure.is_some() {
        return Err(ito_rs::Error::Net("Comix request failed.".into()));
    }
    let final_url = Url::parse(&response.final_url)
        .map_err(|_| ito_rs::Error::Net("Comix response origin unavailable.".into()))?;
    if !approved(&final_url) {
        return Err(ito_rs::Error::Net("Comix response origin refused.".into()));
    }
    Ok(NetResponse {
        status: response.status,
        headers: response.headers,
        body: response.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALLOWANCE: AllowanceV3 = AllowanceV3 {
        transmissions: 1,
        rate_limit_retries: 0,
        challenge_recoveries: 0,
    };
    const NONE: Features = Features {
        pacing: false,
        profile: false,
        cookie_query: false,
        verification: false,
        js_runtime: false,
    };
    const ADVERTISED: Features = Features {
        pacing: true,
        profile: true,
        cookie_query: true,
        verification: true,
        js_runtime: true,
    };

    #[test]
    fn unadvertised_host_receives_no_pacing_or_profile() {
        let request_policy = policy(NONE, FetchKindV3::Xhr, ALLOWANCE, Pace::Walk);
        assert!(request_policy.pacing.is_none());
        assert!(matches!(request_policy.fetch_kind, FetchKindV3::None));
        assert!(matches!(
            request_policy.referrer_policy,
            ReferrerPolicyV3::BrowserDefault
        ));
    }

    #[test]
    fn walk_pace_spaces_chapter_pages_and_site_pace_does_not() {
        let walk = policy(ADVERTISED, FetchKindV3::Xhr, ALLOWANCE, Pace::Walk)
            .pacing
            .expect("pacing advertised");
        assert_eq!(
            (walk.permits, walk.min_gap_ms, walk.jitter_ms),
            (SITE_PERMITS, WALK_MIN_GAP_MS, WALK_JITTER_MS)
        );
        let site = policy(ADVERTISED, FetchKindV3::Xhr, ALLOWANCE, Pace::Site)
            .pacing
            .expect("pacing advertised");
        assert_eq!((site.min_gap_ms, site.jitter_ms), (0, 0));
    }

    #[test]
    fn checked_refuses_host_failures_and_foreign_origins() {
        let base = NetResponseV3 {
            status: 200,
            headers: Default::default(),
            body: Vec::new(),
            final_url: "https://comix.li/api/v1/manga/1".into(),
            meta: ito_rs::net_v3::MetaV3 {
                transmissions: 1,
                rate_limit_retries_used: 0,
                challenge_recoveries_used: 0,
                redirects: 0,
                queue_wait_ms: 0,
            },
            failure: None,
        };
        assert!(checked(base.clone()).is_ok());
        let foreign = NetResponseV3 {
            final_url: "https://example.com/x".into(),
            ..base.clone()
        };
        assert!(checked(foreign).is_err());
        let failed = NetResponseV3 {
            failure: Some(ito_rs::net_v3::NetFailureV3::Network),
            ..base
        };
        assert!(checked(failed).is_err());
    }
}
