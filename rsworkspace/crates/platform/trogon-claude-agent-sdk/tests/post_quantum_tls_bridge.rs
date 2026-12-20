#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Each client has its own test binary: the provider is process-wide, so one
//! client installing it would hide another that does not.

use rustls::NamedGroup;
use trogon_claude_agent_sdk::{BridgeClient, FetchRemoteCredentialsOptions, SensitiveString};
use trogon_std::tls::test_support::KeyExchangeRecorder;

#[tokio::test]
async fn bridge_client_negotiates_post_quantum_key_exchange() {
    let server = KeyExchangeRecorder::start();
    let client = BridgeClient::native().unwrap();

    client
        .fetch_remote_credentials(&FetchRemoteCredentialsOptions {
            session_id: "session_1".to_owned(),
            base_url: format!("https://localhost:{}", server.address().port()),
            access_token: SensitiveString::from("token"),
            timeout: None,
            trusted_device_token: None,
        })
        .await;

    assert_eq!(server.next_group(), Some(NamedGroup::X25519MLKEM768));
}
