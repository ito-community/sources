//! Signed requests and bounded key-rotation recovery using immutable snapshots.

use crate::key::SigningSnapshot;
use crate::query::Query;
use crate::transport::{self, Features, Pace};
use crate::verify::{self, VERIFICATION};
use crate::{BASE_URL, decode, key, sign};
use ito_rs::net::NetResponse;
use ito_rs::protected::{self, ProtectedRequestV1};
use ito_rs::{Error, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::RefCell;

const SIGNING_REJECTED: &str = "Comix rejected the refreshed request signature.";
const BROWSER_CHECK: &str = "Comix needs a browser check before it will respond. Open Comix in the browser and complete its verification check, then retry.";
const NOT_FOUND: &str = "Comix has no series or chapter with that id.";
const REJECTED_PARAMETERS: &str = "Comix rejected the request parameters.";
const FORBIDDEN: &str = "Comix refused the request.";
const MALFORMED: &str = "Comix sent a response this source could not read.";

fn request_url(path: &str, query: &Query, snapshot: &SigningSnapshot) -> String {
    let token = sign::token(&query.message(path), &snapshot.key);
    let encoded = query.encoded();
    let separator = if encoded.is_empty() { "" } else { "&" };
    format!("{BASE_URL}/api/v1{path}?{encoded}{separator}_={token}")
}

/// Signs and decodes each attempt against the same immutable publication.
pub fn get<T: DeserializeOwned>(path: &str, query: &Query) -> Result<T> {
    let features = Features::detect()?;
    let budget = RefCell::new(crate::bootstrap::ApiBudget::new());
    let snapshot = key::acquire(&mut budget.borrow_mut(), features)?;
    let observed = if features.verification {
        verify::observe()?
    } else {
        None
    };
    let mut first = Some(snapshot);
    get_with(
        path,
        query,
        || {
            budget.borrow().ensure_remaining()?;
            first
                .take()
                .map_or_else(|| key::acquire(&mut budget.borrow_mut(), features), Ok)
        },
        |url| {
            let pace = if path.ends_with("/chapters") {
                transport::chapter_page_pace(features)?
            } else {
                Pace::Site
            };
            budget.borrow_mut().fetch(url, features, pace)
        },
        |request| {
            protected::call(request).map_err(|error| {
                key::protected_error(key::ProtectedStage::MaterialInvalidate, error)
            })?;
            Ok(())
        },
        || {
            if !features.verification {
                return Err(Error::NeedsLogin(VERIFICATION.into()));
            }
            budget.borrow().ensure_remaining()?;
            match verify::acquire(observed.as_ref())? {
                ito_rs::verification::Access::Verified(_) => Ok(()),
                ito_rs::verification::Access::Lease(lease) => verify::run(
                    lease,
                    &mut verify::WafHttp::new(features, &mut budget.borrow_mut()),
                ),
                _ => Err(Error::Host(
                    "Comix verification protocol unsupported.".into(),
                )),
            }
        },
    )
}

fn get_with<T: DeserializeOwned>(
    path: &str,
    query: &Query,
    mut acquire: impl FnMut() -> Result<SigningSnapshot>,
    mut send: impl FnMut(&str) -> Result<NetResponse>,
    mut invalidate: impl FnMut(&ProtectedRequestV1) -> Result<()>,
    mut recover: impl FnMut() -> Result<()>,
) -> Result<T> {
    let mut snapshot = acquire()?;
    let mut refreshed = false;
    let mut verified = false;
    loop {
        let response = send(&request_url(path, query, &snapshot))?;
        // HTML verification failures must keep their actionable existing outcome.
        if response.status == 403 && is_browser_check(&response) {
            return Err(failure(&response));
        }
        if !(200..300).contains(&response.status)
            && header(&response, "x-enc") != Some("2")
            && serde_json::from_slice::<Value>(&response.body).is_err()
        {
            return Err(failure(&response));
        }
        let body = read_body(&response, &snapshot)?;
        let rejected = body
            .get("code")
            .and_then(Value::as_str)
            .is_some_and(|code| matches!(code, "key_retired" | "invalid_token"));
        if rejected {
            invalidate(&ProtectedRequestV1::invalidate_rejected(
                BASE_URL,
                key::RESOURCE,
                &snapshot.publication.generation,
            ))?;
            if refreshed {
                return Err(Error::Host(SIGNING_REJECTED.into()));
            }
            refreshed = true;
            snapshot = acquire()?;
            continue;
        }
        if body.get("error").and_then(Value::as_str) == Some("captcha_required") {
            if verified {
                return Err(Error::NeedsLogin(VERIFICATION.into()));
            }
            verified = true;
            recover()?;
            continue;
        }
        if !(200..300).contains(&response.status) {
            return Err(failure(&response));
        }
        let result = serde_json::from_value(unwrap_envelope(body)).map_err(|_| malformed())?;
        if let Some(build) = header(&response, "x-build-id")
            && let Some(order) = key::build_order(build)
            && let Some(current) = snapshot.publication.build_order.as_deref()
            && key::newer_order(&order, current)
        {
            // The host retains the high-water mark and atomically ignores repeated hints.
            invalidate(&ProtectedRequestV1::invalidate_new_build(
                BASE_URL,
                key::RESOURCE,
                &snapshot.publication.generation,
                build,
                order,
            ))?;
        }
        return Ok(result);
    }
}

fn malformed() -> Error {
    Error::Server(MALFORMED.into())
}

fn read_body(response: &NetResponse, snapshot: &SigningSnapshot) -> Result<Value> {
    if header(response, "x-enc") == Some("2") {
        #[derive(serde::Deserialize)]
        struct SealedEnvelope {
            e: String,
        }
        let envelope: SealedEnvelope =
            serde_json::from_slice(&response.body).map_err(|_| malformed())?;
        let plain = decode::decode(&envelope.e, &snapshot.key.material).map_err(|_| malformed())?;
        return serde_json::from_slice(&plain).map_err(|_| malformed());
    }
    serde_json::from_slice(&response.body).map_err(|_| malformed())
}

fn unwrap_envelope(value: Value) -> Value {
    match value {
        Value::Object(mut map)
            if map.get("status").and_then(Value::as_str) == Some("ok")
                && map.contains_key("result") =>
        {
            map.remove("result").unwrap_or_default()
        }
        other => other,
    }
}

fn failure(response: &NetResponse) -> Error {
    let body: Option<Value> = serde_json::from_slice(&response.body).ok();
    let field = |name: &str| {
        body.as_ref()
            .and_then(|b| b.get(name))
            .and_then(Value::as_str)
    };
    match response.status {
        403 if field("error") == Some("captcha_required") => Error::NeedsLogin(VERIFICATION.into()),
        403 if is_browser_check(response) => Error::NeedsLogin(BROWSER_CHECK.into()),
        403 if matches!(
            field("code"),
            Some("key_retired" | "missing_token" | "invalid_token")
        ) =>
        {
            Error::Host(SIGNING_REJECTED.into())
        }
        403 => Error::Server(FORBIDDEN.into()),
        404 => Error::NotFound(NOT_FOUND.into()),
        422 => Error::Server(REJECTED_PARAMETERS.into()),
        status => Error::Server(format!("Comix returned HTTP status {status}")),
    }
}

fn is_browser_check(response: &NetResponse) -> bool {
    header(response, "cf-mitigated") == Some("challenge")
        || response.body.trim_ascii_start().first() == Some(&b'<')
}

fn header<'a>(response: &'a NetResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::protected::InvalidationReasonV1;
    const SEALED: &str = include_str!("../tests/fixtures/xw6nq-envelope.txt");

    fn snapshot(generation: &str) -> SigningSnapshot {
        SigningSnapshot {
            key: key::SigningKey::fixture(),
            publication: ito_rs::protected::SnapshotV1 {
                generation: generation.into(),
                build_id: "1".into(),
                build_order: Some("01".into()),
                payload_b64: String::new(),
                expires_in_ms: 1000,
            },
        }
    }

    fn response(status: i32, headers: &[(&str, &str)], body: &str) -> NetResponse {
        NetResponse {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn signed_url_preserves_protocol_vectors() {
        assert_eq!(
            request_url("/manga/8v88", &Query::new(), &snapshot("old")),
            "https://comix.to/api/v1/manga/8v88?_=etu.0w2lzYlCZW5Pil0m"
        );
        let query = Query::new()
            .int("limit", 20)
            .order("number", "desc")
            .int("page", 1)
            .int("v", 0)
            .int("w", 0);
        assert_eq!(
            request_url("/manga/8v88/chapters", &query, &snapshot("old")),
            "https://comix.to/api/v1/manga/8v88/chapters?limit=20&order%5Bnumber%5D=desc&page=1&v=0&w=0&_=etu.RrmtJju8KbY3vC6y"
        );
    }

    #[test]
    fn malformed_sealed_envelopes_never_become_plain_success() {
        for body in [
            r#"{"status":"ok","result":[]}"#,
            r#"{"e":123}"#,
            r#"{"e":"%%%"}"#,
            r#"{"e":"AAAA","e":"BBBB"}"#,
        ] {
            assert!(read_body(&response(200, &[("X-Enc", "2")], body), &snapshot("old")).is_err());
        }
        let value = read_body(
            &response(200, &[], r#"{"status":"ok","result":{"hid":"1"}}"#),
            &snapshot("old"),
        )
        .expect("plain");
        assert_eq!(unwrap_envelope(value)["hid"], "1");
    }

    #[test]
    fn rotation_reacquires_once_and_stops_after_second_rejection() {
        let mut acquired = 0;
        let mut sent = 0;
        let mut generations = Vec::new();
        let result: Result<Value> = get_with(
            "/manga/1",
            &Query::new(),
            || {
                acquired += 1;
                Ok(snapshot(if acquired == 1 { "old" } else { "new" }))
            },
            |_| {
                sent += 1;
                Ok(response(403, &[], r#"{"code":"key_retired"}"#))
            },
            |request| {
                if let ProtectedRequestV1::Invalidate {
                    generation,
                    reason: InvalidationReasonV1::Rejected,
                    ..
                } = request
                {
                    generations.push(generation.clone());
                }
                Ok(())
            },
            || Err(Error::NeedsLogin(VERIFICATION.into())),
        );
        assert!(matches!(result, Err(Error::Host(_))));
        assert_eq!(acquired, 2);
        assert_eq!(sent, 2);
        assert_eq!(generations, ["old", "new"]);
    }

    #[test]
    fn concurrent_publication_does_not_change_inflight_decode_or_invalidation() {
        let mut current = snapshot("old");
        let mut invalidated = String::new();
        let body = format!(r#"{{"e":"{SEALED}"}}"#);
        let result: Value = get_with(
            "/manga/xw6nq",
            &Query::new(),
            || Ok(std::mem::replace(&mut current, snapshot("concurrent-new"))),
            |url| {
                assert!(url.contains("_=etu."));
                Ok(response(200, &[("x-enc", "2"), ("x-build-id", "2")], &body))
            },
            |request| {
                if let ProtectedRequestV1::Invalidate {
                    generation,
                    reason: InvalidationReasonV1::NewBuild,
                    ..
                } = request
                {
                    invalidated = generation.clone();
                }
                Ok(())
            },
            || Err(Error::NeedsLogin(VERIFICATION.into())),
        )
        .expect("inflight response uses old mask");
        assert_eq!(result["hid"], "xw6nq");
        assert_eq!(invalidated, "old");
        assert_eq!(current.publication.generation, "concurrent-new");
    }

    #[test]
    fn obsolete_rejection_reuses_current_publication() {
        let mut acquired = 0;
        let mut sent = 0;
        let value: Value = get_with("/manga/1", &Query::new(), || {
            acquired += 1;
            Ok(snapshot(if acquired == 1 { "obsolete" } else { "current" }))
        }, |_| {
            sent += 1;
            Ok(if sent == 1 { response(403, &[], r#"{"code":"invalid_token"}"#) }
                else { response(200, &[], r#"{"status":"ok","result":{"hid":"1"}}"#) })
        }, |request| {
            assert!(matches!(request, ProtectedRequestV1::Invalidate { generation, reason: InvalidationReasonV1::Rejected, .. } if generation == "obsolete"));
            Ok(())
        }, || Err(Error::NeedsLogin(VERIFICATION.into()))).expect("refresh after obsolete rejection");
        assert_eq!(value["hid"], "1");
        assert_eq!(sent, 2);
    }

    #[test]
    fn key_and_waf_recovery_have_independent_single_use_budgets() {
        for refusals in [
            [
                r#"{"code":"key_retired"}"#,
                r#"{"error":"captcha_required"}"#,
            ],
            [
                r#"{"error":"captcha_required"}"#,
                r#"{"code":"invalid_token"}"#,
            ],
        ] {
            let mut acquired = 0;
            let mut sent = 0;
            let mut solved = 0;
            let value: Value = get_with(
                "/manga/1",
                &Query::new(),
                || {
                    acquired += 1;
                    Ok(snapshot("fixture"))
                },
                |_| {
                    let body = refusals.get(sent).copied();
                    sent += 1;
                    Ok(match body {
                        Some(body) => response(403, &[], body),
                        None => response(200, &[], r#"{"status":"ok","result":{"hid":"1"}}"#),
                    })
                },
                |_| Ok(()),
                || {
                    solved += 1;
                    Ok(())
                },
            )
            .expect("both recovery orders succeed");
            assert_eq!(value["hid"], "1");
            assert_eq!((acquired, sent, solved), (2, 3, 1));
        }
    }

    #[test]
    fn repeated_captcha_and_unavailable_verification_do_not_solve_again() {
        for available in [false, true] {
            let mut sent = 0;
            let mut solved = 0;
            let result: Result<Value> = get_with(
                "/manga/1",
                &Query::new(),
                || Ok(snapshot("fixture")),
                |_| {
                    sent += 1;
                    Ok(response(403, &[], r#"{"error":"captcha_required"}"#))
                },
                |_| Ok(()),
                || {
                    solved += 1;
                    if available {
                        Ok(())
                    } else {
                        Err(Error::NeedsLogin(VERIFICATION.into()))
                    }
                },
            );
            assert!(matches!(result, Err(Error::NeedsLogin(_))));
            assert_eq!(solved, 1);
            assert_eq!(sent, if available { 2 } else { 1 });
        }
    }

    #[test]
    fn cold_and_refresh_flows_stop_before_a_seventh_network_attempt() {
        use crate::bootstrap::ApiBudget;
        use ito_rs::net_v3::{AllowanceV3, MetaV3, NetResponseV3};
        use std::cell::Cell;

        for (cold, refusals) in [
            (true, vec![r#"{"error":"captcha_required"}"#]),
            (true, vec![r#"{"code":"key_retired"}"#]),
            (
                false,
                vec![
                    r#"{"code":"key_retired"}"#,
                    r#"{"error":"captcha_required"}"#,
                ],
            ),
        ] {
            let budget = RefCell::new(ApiBudget::new());
            let attempted = Cell::new(0);
            let transmit = |status, body: &str| {
                let response = budget.borrow_mut().send_with(
                    AllowanceV3 {
                        transmissions: 1,
                        rate_limit_retries: 0,
                        challenge_recoveries: 0,
                    },
                    |allowance| {
                        assert_eq!(allowance.transmissions, 1);
                        attempted.set(attempted.get() + 1);
                        Ok(NetResponseV3 {
                            status,
                            headers: Default::default(),
                            body: body.as_bytes().to_vec(),
                            final_url: "https://comix.to/home".into(),
                            meta: MetaV3 {
                                transmissions: 1,
                                rate_limit_retries_used: 0,
                                challenge_recoveries_used: 0,
                                redirects: 0,
                                queue_wait_ms: 0,
                            },
                            failure: None,
                        })
                    },
                )?;
                transport::checked(response)
            };
            let mut acquisitions = 0;
            let mut responses = refusals.into_iter();
            let result: Result<Value> = get_with(
                "/manga/1",
                &Query::new(),
                || {
                    acquisitions += 1;
                    // A cache miss (initial or after invalidation) fetches document/main/module.
                    if cold || acquisitions > 1 {
                        for _ in 0..3 {
                            transmit(200, "")?;
                        }
                    }
                    Ok(snapshot("fixture"))
                },
                |_| match responses.next() {
                    Some(body) => transmit(403, body),
                    None => transmit(200, r#"{"hid":"1"}"#),
                },
                |_| Ok(()),
                || {
                    transmit(200, "sitekey: 'fixture'")?;
                    transmit(200, r#"{"success":true}"#)?;
                    Ok(())
                },
            );
            assert!(matches!(result, Err(Error::Net(_))));
            assert_eq!(attempted.get(), 6);
        }
    }

    #[test]
    fn existing_verification_and_status_failures_remain_actionable() {
        assert!(matches!(
            failure(&response(403, &[], r#"{"error":"captcha_required"}"#)),
            Error::NeedsLogin(_)
        ));
        assert!(matches!(
            failure(&response(403, &[("cf-mitigated", "challenge")], "{}")),
            Error::NeedsLogin(_)
        ));
        assert!(matches!(
            failure(&response(403, &[], "<!DOCTYPE html>")),
            Error::NeedsLogin(_)
        ));
        assert!(matches!(
            failure(&response(404, &[], "{}")),
            Error::NotFound(_)
        ));
        assert!(matches!(
            failure(&response(422, &[], "{}")),
            Error::Server(_)
        ));
        assert!(matches!(failure(&response(500, &[], "")), Error::Server(_)));
    }
}
