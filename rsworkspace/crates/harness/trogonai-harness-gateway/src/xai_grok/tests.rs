use trogonai_harness_types::{CredentialAccountId, CredentialLease, DirectCredentialLease};

use super::*;

#[test]
fn host_managed_grok_request_auth_omits_subscription_headers() {
    let auth = request_auth_headers(CredentialLease::HostManaged);
    assert!(auth.authorization.is_none());
    assert!(!auth.include_subscription_headers);
}

#[test]
fn direct_grok_request_auth_includes_subscription_headers() {
    let account = CredentialAccountId::parse("acct_grok").expect("account");
    let auth = request_auth_headers(CredentialLease::Direct(DirectCredentialLease {
        secret: None,
        source: None,
        account_id: Some(&account),
        tenant_context: None,
    }));
    assert!(auth.include_subscription_headers);
    assert_eq!(auth.account_id.as_deref(), Some("acct_grok"));
}

#[test]
fn a_loopback_override_moves_the_grok_responses_endpoint() {
    let endpoint = resolve_responses_endpoint(Some("http://127.0.0.1:8787/responses")).expect("endpoint");
    assert_eq!(endpoint, "http://127.0.0.1:8787/responses");
}

#[test]
fn request_deadline_expired_is_true_once_now_reaches_the_deadline() {
    let deadline = UnixMillis::new(1_000);
    assert!(!request_deadline_expired(UnixMillis::new(999), Some(deadline)));
    assert!(request_deadline_expired(UnixMillis::new(1_000), Some(deadline)));
}

#[test]
fn grok_stream_headers_name_the_model_and_session() {
    let headers = build_stream_headers(
        &GrokRequestAuth {
            include_subscription_headers: true,
            ..GrokRequestAuth::default()
        },
        "grok-4.5",
        Some("sess_1"),
        Some("2025.1.1"),
    );
    assert!(headers.iter().any(|(name, _)| *name == "x-grok-model-override"));
    assert!(
        headers
            .iter()
            .any(|(name, value)| *name == "x-grok-conv-id" && value == "sess_1")
    );
}
