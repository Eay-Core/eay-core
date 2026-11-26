//! PKCE, JWT claim parsing and the manual-token fallback shared by every OAuth flow.

use super::error::OAuthError;

use crate::store::GatewayStore;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::parse_callback_code_or_token;

pub fn generate_pkce_verifier() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn generate_pkce_challenge(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let hash = hasher.finalize();
    URL_SAFE_NO_PAD.encode(hash)
}

pub fn extract_jwt_claims(token: &str) -> Option<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    let payload = parts[1];
    // Try URL_SAFE_NO_PAD first
    if let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload) {
        if let Ok(claims) = serde_json::from_slice::<Value>(&bytes) {
            return Some(claims);
        }
    }
    // Try with padding
    if let Ok(bytes) = base64::engine::general_purpose::URL_SAFE.decode(payload) {
        if let Ok(claims) = serde_json::from_slice::<Value>(&bytes) {
            return Some(claims);
        }
    }
    None
}

// ----------------------------------------------------------------------------
// Universal Token / Direct Fallback for Claude, Kimi, Muse, Nous, Kilocode
// ----------------------------------------------------------------------------
pub async fn complete_generic_token_flow(
    store: &GatewayStore,
    provider: &str,
    input_str: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    let token = parse_callback_code_or_token(input_str);
    if token.is_empty() {
        return Err(OAuthError::InvalidInput("Provided token or callback was empty"));
    }

    let claims = extract_jwt_claims(&token);
    let email = claims.as_ref().and_then(|c| c.get("email").and_then(|v| v.as_str())).map(String::from);

    let cred = json!({
        "access_token": token,
        "token": token,
        "email": email
    });

    store.update_or_save_account(provider, &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;

    Ok(())
}

pub(super) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_the_rfc_7636_test_vector() {
        // RFC 7636 appendix B.
        assert_eq!(generate_pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn pkce_verifier_is_url_safe_and_long_enough() {
        let v = generate_pkce_verifier();
        assert!((43..=128).contains(&v.len()), "RFC 7636 requires 43..=128 characters, got {}", v.len());
        assert!(v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn pkce_verifiers_are_not_reused() {
        assert_ne!(generate_pkce_verifier(), generate_pkce_verifier());
    }

    fn jwt(payload: &str) -> String {
        format!("header.{}.signature", URL_SAFE_NO_PAD.encode(payload))
    }

    #[test]
    fn jwt_claims_are_read_from_the_payload_segment() {
        assert_eq!(extract_jwt_claims(&jwt(r#"{"sub":"u1"}"#)).unwrap()["sub"], "u1");
    }

    #[test]
    fn a_token_without_a_payload_has_no_claims() {
        assert!(extract_jwt_claims("not-a-jwt").is_none());
    }

    #[test]
    fn a_payload_that_is_not_json_has_no_claims() {
        assert!(extract_jwt_claims(&jwt("plain text")).is_none());
    }

    #[test]
    fn padded_base64_payloads_are_accepted() {
        let padded = format!("h.{}.s", base64::engine::general_purpose::URL_SAFE.encode(r#"{"a":1}"#));
        assert_eq!(extract_jwt_claims(&padded).unwrap()["a"], 1);
    }
}
