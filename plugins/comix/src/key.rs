//! Validated, immutable signing and response-decoding material.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ito_rs::protected::{
    self, CandidateV1, ExtractionFailureV1, ProtectedError, ProtectedErrorCode, ProtectedRequestV1,
    ProtectedValueV1, SnapshotV1,
};
use ito_rs::script::ScriptErrorCode;
use ito_rs::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;

pub(crate) const RESOURCE: &str = "comix.signing.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Material {
    kid: String,
    material: Vec<u8>,
}

pub(crate) struct SigningKey {
    pub(crate) kid: String,
    pub(crate) material: [u8; 1088],
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKey([REDACTED])")
    }
}

impl SigningKey {
    pub(crate) fn parse(bytes: &[u8]) -> std::result::Result<Self, ExtractionFailureV1> {
        let value: Material =
            serde_json::from_slice(bytes).map_err(|_| ExtractionFailureV1::InvalidMaterial)?;
        if value.kid.is_empty()
            || value.kid.len() > 128
            || !value
                .kid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(ExtractionFailureV1::InvalidMaterial);
        }
        let material = value
            .material
            .try_into()
            .map_err(|_| ExtractionFailureV1::InvalidMaterial)?;
        Ok(Self {
            kid: value.kid,
            material,
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self {
            kid: crate::key_fixture::KEY_ID.into(),
            material: crate::key_fixture::KEY_MATERIAL,
        }
    }
}

pub(crate) struct SigningSnapshot {
    pub(crate) publication: SnapshotV1,
    pub(crate) key: SigningKey,
}

impl fmt::Debug for SigningSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningSnapshot([REDACTED])")
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ProtectedStage {
    Capabilities,
    MaterialAcquire,
    MaterialValidate,
    MaterialInvalidate,
    CookieState,
    VerificationStatus,
    VerificationAcquire,
    VerificationSolve,
    VerificationComplete,
    VerificationFail,
}

pub(crate) fn protected_error(stage: ProtectedStage, error: ProtectedError) -> Error {
    protected_error_details(stage, error, None)
}

fn protected_error_details(
    stage: ProtectedStage,
    error: ProtectedError,
    extraction: Option<(ExtractionFailureV1, Option<ScriptErrorCode>)>,
) -> Error {
    use std::fmt::Write;

    // Only fixed enums and the host's retry delay, never input data.
    let mut message = format!(
        "Comix protected-source operation failed (stage={stage:?}, code={:?}",
        error.code()
    );
    if let Some((reason, script)) = extraction {
        let _ = write!(message, ", extraction_reason={reason:?}");
        if let Some(script) = script {
            let _ = write!(message, ", script_error={script:?}");
        }
    }
    if let Some(delay) = error.retry_after_ms() {
        let _ = write!(message, ", retry_after_ms={delay}");
    }
    message.push_str(").");
    Error::Host(message)
}

pub(crate) fn candidate(
    build_id: String,
    text: &str,
) -> std::result::Result<CandidateV1, ExtractionFailureV1> {
    let key = SigningKey::parse(text.as_bytes())?;
    // Store our validated representation, never an unchecked script response.
    #[derive(Serialize)]
    struct Payload<'a> {
        kid: &'a str,
        material: &'a [u8],
    }
    let payload = serde_json::to_vec(&Payload {
        kid: &key.kid,
        material: &key.material,
    })
    .map_err(|_| ExtractionFailureV1::InvalidMaterial)?;
    Ok(CandidateV1 {
        build_order: build_order(&build_id),
        build_id,
        payload_b64: STANDARD.encode(payload),
    })
}

pub(crate) fn acquire(
    budget: &mut crate::bootstrap::ApiBudget,
    features: crate::transport::Features,
) -> Result<SigningSnapshot> {
    match protected::call(&ProtectedRequestV1::capabilities())
        .map_err(|error| protected_error(ProtectedStage::Capabilities, error))?
    {
        ProtectedValueV1::Capabilities { features: names }
            if (features.js_runtime || names.iter().any(|f| f == "script_eval_v1"))
                && names.iter().any(|f| f == "derived_cache_v1")
                && names.iter().any(|f| f == "net_v3") => {}
        _ => {
            return Err(protected_error(
                ProtectedStage::Capabilities,
                ProtectedError::new(ProtectedErrorCode::CapabilityUnavailable),
            ));
        }
    }
    let mut extraction = None;
    let publication = protected::get_or_refresh_with(
        &ProtectedRequestV1::acquire(crate::BASE_URL, RESOURCE),
        || {
            crate::bootstrap::extract(budget, features).map_err(|error| {
                extraction = Some((error.reason, error.script));
                (error.reason, ProtectedError::new(error.code))
            })
        },
    )
    .map_err(|error| {
        protected_error_details(ProtectedStage::MaterialAcquire, error, extraction)
    })?;
    let invalid = || {
        protected_error(
            ProtectedStage::MaterialValidate,
            ProtectedError::new(ProtectedErrorCode::CandidateInvalid),
        )
    };
    let bytes = STANDARD
        .decode(&publication.payload_b64)
        .map_err(|_| invalid())?;
    let key = SigningKey::parse(&bytes).map_err(|_| invalid())?;
    Ok(SigningSnapshot { publication, key })
}

/// Converts a base-36 build to bounded, canonical unsigned big-endian bytes.
pub(crate) fn build_order(build: &str) -> Option<String> {
    if build.is_empty() || build.len() > 128 {
        return None;
    }
    let mut bytes = vec![0u8];
    for digit in build.bytes() {
        let mut carry = match digit {
            b'0'..=b'9' => u16::from(digit - b'0'),
            b'a'..=b'z' => u16::from(digit - b'a' + 10),
            b'A'..=b'Z' => u16::from(digit - b'A' + 10),
            _ => return None,
        };
        for byte in bytes.iter_mut().rev() {
            let next = u16::from(*byte) * 36 + carry;
            *byte = next as u8;
            carry = next >> 8;
        }
        if carry != 0 {
            bytes.insert(0, carry as u8);
        }
        if bytes.len() > 32 {
            return None;
        }
    }
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn newer_order(candidate: &str, current: &str) -> bool {
    (candidate.len(), candidate) > (current.len(), current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_cooldown_reports_the_host_retry_delay() {
        let error = protected_error(
            ProtectedStage::MaterialAcquire,
            ProtectedError::cooldown(12345),
        );
        let Error::Host(message) = error else {
            panic!("expected a host error");
        };
        assert_eq!(
            message,
            "Comix protected-source operation failed (stage=MaterialAcquire, code=CacheCooldown, retry_after_ms=12345)."
        );
    }

    #[test]
    fn initial_material_failure_reports_its_typed_extraction_reason() {
        let Error::Host(message) = protected_error_details(
            ProtectedStage::MaterialAcquire,
            ProtectedError::new(ProtectedErrorCode::CandidateInvalid),
            Some((ExtractionFailureV1::DiscoveryFailed, None)),
        ) else {
            panic!("expected a host error");
        };
        assert_eq!(
            message,
            "Comix protected-source operation failed (stage=MaterialAcquire, code=CandidateInvalid, extraction_reason=DiscoveryFailed)."
        );
    }

    #[test]
    fn script_failures_report_the_engine_code_by_name() {
        let Error::Host(message) = protected_error_details(
            ProtectedStage::MaterialAcquire,
            ProtectedError::new(ProtectedErrorCode::CandidateInvalid),
            Some((
                ExtractionFailureV1::ScriptFailed,
                Some(ScriptErrorCode::HeapLimit),
            )),
        ) else {
            panic!("expected a host error");
        };
        assert_eq!(
            message,
            "Comix protected-source operation failed (stage=MaterialAcquire, code=CandidateInvalid, extraction_reason=ScriptFailed, script_error=HeapLimit)."
        );
    }

    #[test]
    fn rejects_non_integral_out_of_range_and_wrong_length_material() {
        for material in ["[1.5]", "[-1]", "[256]", "[]"] {
            let text = format!(r#"{{"kid":"test","material":{material}}}"#);
            assert!(SigningKey::parse(text.as_bytes()).is_err());
        }
        let mut value = serde_json::json!({"kid":"test", "material":vec![0;1088]});
        assert!(SigningKey::parse(value.to_string().as_bytes()).is_ok());
        value["kid"] = serde_json::json!("bad\nkey");
        assert!(SigningKey::parse(value.to_string().as_bytes()).is_err());
    }

    #[test]
    fn orders_builds_without_integer_overflow() {
        assert_eq!(build_order("000z"), Some("23".into()));
        assert_eq!(build_order("10"), Some("24".into()));
        assert_eq!(build_order("0"), Some("00".into()));
        assert!(newer_order("0100", "ff"));
        assert!(build_order(&"z".repeat(128)).is_none());
        assert!(build_order("-1").is_none());
    }
}
