//! Encrypted API response bodies.
//!
//! A response with the header `X-Enc: 1` is a 12-byte nonce followed by AES-256-GCM ciphertext and
//! tag, with no associated data. The plaintext is JSON, or raw DEFLATE (no zlib header) of JSON.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};

const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
/// Upper bound on an inflated body, so a malformed stream cannot exhaust memory.
const MAX_INFLATED: usize = 16 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum BodyError {
    /// The body is too short to hold a nonce and a tag.
    Truncated,
    /// The key does not authenticate the body.
    Unauthenticated,
    /// The plaintext is neither JSON nor DEFLATE of JSON.
    Unrecognized,
}

/// Decrypts an encrypted body and returns its JSON text as bytes.
pub fn decrypt(key: &[u8; 32], body: &[u8]) -> Result<Vec<u8>, BodyError> {
    if body.len() < NONCE_BYTES + TAG_BYTES {
        return Err(BodyError::Truncated);
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| BodyError::Unauthenticated)?;
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&body[..NONCE_BYTES]),
            &body[NONCE_BYTES..],
        )
        .map_err(|_| BodyError::Unauthenticated)?;
    json_or_inflate(plain)
}

/// Returns `plain` when it is JSON, otherwise its raw-DEFLATE expansion when that is JSON.
fn json_or_inflate(plain: Vec<u8>) -> Result<Vec<u8>, BodyError> {
    if is_json(&plain) {
        return Ok(plain);
    }
    let inflated = miniz_oxide::inflate::decompress_to_vec_with_limit(&plain, MAX_INFLATED)
        .map_err(|_| BodyError::Unrecognized)?;
    if is_json(&inflated) {
        Ok(inflated)
    } else {
        Err(BodyError::Unrecognized)
    }
}

fn is_json(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic key; the nonce is fixed so the tests are deterministic.
    const KEY: [u8; 32] = *b"0123456789abcdef0123456789abcdef";
    const NONCE: [u8; 12] = *b"unique nonce";

    fn seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
        let cipher = Aes256Gcm::new_from_slice(key).unwrap();
        let mut out = NONCE.to_vec();
        out.extend(cipher.encrypt(Nonce::from_slice(&NONCE), plain).unwrap());
        out
    }

    #[test]
    fn json_plaintext_round_trips() {
        let json = br#"{"data":[{"id":"abc"}],"meta":{"has_more":false}}"#;
        assert_eq!(decrypt(&KEY, &seal(&KEY, json)).unwrap(), json);
    }

    #[test]
    fn raw_deflate_of_json_is_inflated() {
        let json =
            br#"{"data":[{"id":"abc","title":"A longer title that repeats repeats repeats"}]}"#;
        let deflated = miniz_oxide::deflate::compress_to_vec(json, 6);
        assert_ne!(deflated.as_slice(), json.as_slice());
        assert_eq!(decrypt(&KEY, &seal(&KEY, &deflated)).unwrap(), json);
    }

    #[test]
    fn wrong_key_and_tampering_are_rejected() {
        let sealed = seal(&KEY, br#"{"a":1}"#);
        let mut other = KEY;
        other[0] ^= 1;
        assert_eq!(decrypt(&other, &sealed), Err(BodyError::Unauthenticated));
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert_eq!(decrypt(&KEY, &tampered), Err(BodyError::Unauthenticated));
    }

    #[test]
    fn short_bodies_and_non_json_plaintext_are_rejected() {
        assert_eq!(decrypt(&KEY, &[0; 27]), Err(BodyError::Truncated));
        assert_eq!(
            decrypt(&KEY, &seal(&KEY, b"\x00\x01 neither json nor deflate")),
            Err(BodyError::Unrecognized)
        );
    }
}
