#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Its own test binary for the reason `post_quantum_tls_bridge.rs` gives.

use rustls::NamedGroup;
use trogon_claude_agent_sdk::{Transport, WebSocketOptions, WebSocketTransport};
use trogon_std::tls::test_support::KeyExchangeRecorder;

#[tokio::test]
async fn websocket_transport_negotiates_post_quantum_key_exchange() {
    let server = KeyExchangeRecorder::start();
    let url = format!("wss://localhost:{}", server.address().port());
    let mut transport = WebSocketTransport::new(WebSocketOptions::new(url));

    let refused = transport.connect().await;

    assert!(refused.is_err());
    assert_eq!(server.next_group(), Some(NamedGroup::X25519MLKEM768));
}
