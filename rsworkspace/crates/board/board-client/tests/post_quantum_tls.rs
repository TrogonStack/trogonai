#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use connectrpc::Protocol;
use rustls::NamedGroup;
use trogon_std::tls::test_support::KeyExchangeRecorder;

#[tokio::test]
async fn https_client_negotiates_post_quantum_key_exchange() {
    let server = KeyExchangeRecorder::start();
    let endpoint = format!("https://localhost:{}", server.address().port());
    let client = board_client::connect(&endpoint, Protocol::Connect, None, None).unwrap();

    let refused = client.list_tenant_issue_definitions(Default::default()).await;

    assert!(refused.is_err());
    assert_eq!(server.next_group(), Some(NamedGroup::X25519MLKEM768));
}
