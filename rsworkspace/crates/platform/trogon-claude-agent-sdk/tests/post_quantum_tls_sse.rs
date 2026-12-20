#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Its own test binary for the reason `post_quantum_tls_bridge.rs` gives.

use rustls::NamedGroup;
use trogon_claude_agent_sdk::{SseOptions, SseTransport, Transport};
use trogon_std::tls::test_support::KeyExchangeRecorder;

#[tokio::test]
async fn sse_transport_negotiates_post_quantum_key_exchange() {
    let server = KeyExchangeRecorder::start();
    let url = format!("https://localhost:{}", server.address().port());
    let mut transport = SseTransport::new(SseOptions::new(
        format!("{url}/stream"),
        format!("{url}/send"),
        "session_1",
    ));

    transport.connect().await.unwrap();

    let group = tokio::task::spawn_blocking(move || server.next_group()).await.unwrap();
    assert_eq!(group, Some(NamedGroup::X25519MLKEM768));
    transport.close().await.unwrap();
}
