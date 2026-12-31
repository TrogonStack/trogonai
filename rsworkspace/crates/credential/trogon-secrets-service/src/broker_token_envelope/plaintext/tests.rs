use super::*;
use std::time::Duration;

fn binding(generation: u64) -> TokenSetSealBinding {
    TokenSetSealBinding {
        tenant_id: trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId {
            value: "tenant-node".to_owned(),
        },
        secret_ref: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef { id: "a".repeat(43) },
        purpose: trogonai_secrets_credentials_proto::v1alpha1::CredentialPurpose::Live,
        bundle_generation: generation,
    }
}

fn plaintext(generation: u64) -> TokenSetPlaintext {
    TokenSetPlaintext {
        access_token: SecretString::new("access-token").expect("access"),
        refresh_token: Some(SecretString::new("refresh-token").expect("refresh")),
        token_type: "Bearer".to_owned(),
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::ReportedExpiresAt(Box::new(Timestamp {
                seconds: 2_000,
                nanos: 0,
                ..Default::default()
            }))),
        },
        refresh_token_expires_at: Some(UNIX_EPOCH + Duration::from_secs(3_000)),
        earliest_refresh_at: None,
        granted_scope: Some(vec!["read".to_owned()]),
        issuer: "https://issuer.example".to_owned(),
        resource: Some("https://mcp.example".to_owned()),
        bundle_generation: generation,
        operation_id: "op-1".to_owned(),
        fence: 1,
    }
}

#[test]
fn plaintext_round_trips_through_json() {
    let encoded = encode_plaintext(&plaintext(1)).expect("encode");
    let opened = decode_plaintext(&encoded, &binding(1)).expect("decode");
    assert_eq!(opened.access_token.as_str(), "access-token");
    assert_eq!(
        opened.refresh_token.as_ref().map(SecretString::as_str),
        Some("refresh-token")
    );
    assert!(
        !serde_json::from_slice::<serde_json::Value>(&encoded)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("earliest_refresh_at")
    );
    assert_eq!(opened.earliest_refresh_at, None);
    assert_eq!(opened.bundle_generation, 1);
    assert_eq!(opened.operation_id, "op-1");
    assert_eq!(opened.fence, 1);
}

#[test]
fn plaintext_refuses_a_different_bundle_generation() {
    let encoded = encode_plaintext(&plaintext(1)).expect("encode");
    assert_eq!(
        decode_plaintext(&encoded, &binding(2)).expect_err("generation mismatch"),
        PlaintextError::Integrity
    );
}

#[test]
fn plaintext_json_does_not_expose_tokens_in_debug_output() {
    let encoded = encode_plaintext(&plaintext(1)).expect("encode");
    let json: TokenSetJson = serde_json::from_slice(&encoded).expect("json");
    let debug = format!("{json:?}");
    assert!(!debug.contains("access-token"));
    assert!(!debug.contains("refresh-token"));
}
