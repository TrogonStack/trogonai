#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The binary is run as a process so nothing but its own startup chooses the TLS provider.

mod common;

use rustls::NamedGroup;
use trogon_std::tls::test_support::KeyExchangeRecorder;

async fn run_until_tls_is_refused(config: String) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(&path, config).unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_mcp-postgres"))
        .arg(&path)
        .env("MCP_POSTGRES_SPICEDB_TOKEN", "test-token")
        .env(
            "MCP_POSTGRES_ANALYTICS_DSN",
            "postgres://postgres:postgres@127.0.0.1:1/postgres",
        )
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
}

#[tokio::test]
async fn issuer_key_fetch_negotiates_post_quantum_key_exchange() {
    let server = KeyExchangeRecorder::start();
    let jwks_uri = format!("https://localhost:{}/jwks", server.address().port());
    let config = include_str!("../examples/config.toml")
        .replace("https://identity.example.com/.well-known/jwks.json", &jwks_uri);

    run_until_tls_is_refused(config).await;

    assert_eq!(server.next_group(), Some(NamedGroup::X25519MLKEM768));
}

#[tokio::test]
async fn spicedb_connection_negotiates_post_quantum_key_exchange() {
    let server = KeyExchangeRecorder::start();
    let issuer = common::TestIssuer::new().await;
    let spicedb = format!("https://localhost:{}", server.address().port());
    let config = include_str!("../examples/config.toml")
        .replace("http://127.0.0.1:50051", &spicedb)
        .replace("https://identity.example.com/.well-known/jwks.json", &issuer.jwks_uri)
        .replace("https://identity.example.com", &issuer.issuer);

    run_until_tls_is_refused(config).await;

    assert_eq!(server.next_group(), Some(NamedGroup::X25519MLKEM768));
}
