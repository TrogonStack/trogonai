use super::*;
use crate::{AUTH_FIELD, DispatchSigner, DispatchVerifier, EnforcementMode, OP_LEASE_DISPATCH};
use std::time::Duration;

const SORTED: &str = r#"{"lease_id":"demo","request":{"a":1,"tenant":"test","z":2},"z":3}"#;
const INSERTION: &str = r#"{"z":3,"request":{"z":2,"tenant":"test","a":1},"lease_id":"demo"}"#;

#[test]
fn new_dispatches_and_both_legacy_json_orders_interoperate() -> Result<(), Box<dyn std::error::Error>> {
    let signer = DispatchSigner::new("test", [42; 32]);
    let now = UNIX_EPOCH + Duration::from_secs(120);
    let signed = signer.sign_payload_at(INSERTION.as_bytes(), OP_LEASE_DISPATCH, now)?;
    let mut value: Value = serde_json::from_slice(&signed)?;
    let auth: DispatchAuth = serde_json::from_value(value[AUTH_FIELD].clone())?;
    assert_eq!(auth.body_sha256.as_str(), sha256_hex(SORTED.as_bytes()));
    let envelope = serde_json::to_string(&value[AUTH_FIELD])?;
    assert_eq!(
        String::from_utf8(signed)?,
        format!(r#"{},"dispatch_auth":{envelope}}}"#, &SORTED[..SORTED.len() - 1])
    );
    for (body, sorted) in [(SORTED, true), (INSERTION, false)] {
        let mut legacy = auth.clone();
        legacy.body_sha256 = sha256_digest(body.as_bytes())?;
        signer.seal(&mut legacy);
        let envelope = serde_json::to_string(&legacy)?;
        let wire = if sorted {
            format!(r#"{{"dispatch_auth":{envelope},{}"#, &body[1..])
        } else {
            format!(r#"{},"dispatch_auth":{envelope}}}"#, &body[..body.len() - 1])
        };
        let verifier = DispatchVerifier::new(EnforcementMode::Require).with_key("test", &signer.public_key_b64())?;
        value = serde_json::from_str(&wire)?;
        verifier.verify_value(&mut value, OP_LEASE_DISPATCH, None, now)?;
        assert_eq!(serde_json::to_string(&value)?, body);
    }
    Ok(())
}
