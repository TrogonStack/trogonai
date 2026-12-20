use super::*;

#[test]
fn requires_secure_remote_relays_and_rejects_credentials_or_fragments() {
    for endpoint in [
        "ws://127.0.0.1:8000/relay",
        "ws://localhost/",
        "ws://[::1]:9000/",
        "wss://relay.example.org/",
    ] {
        assert!(request(endpoint, None).is_ok(), "{endpoint}");
    }
    for endpoint in [
        "ws://relay.example.org/",
        "http://127.0.0.1/",
        "wss://user:password@relay.example.org/",
        "wss://relay.example.org/#fragment",
        "wss://relay.example.org/\r\nInjected: yes",
    ] {
        assert!(
            matches!(request(endpoint, None), Err(RelayError::Endpoint)),
            "{endpoint}"
        );
    }
}

#[test]
fn origin_is_an_origin_and_cannot_inject_headers() -> Result<(), RelayError> {
    let valid = request("wss://relay.example.org/", Some("https://console.example.org:443/"))?;
    assert_eq!(
        valid.headers().get(ORIGIN).and_then(|value| value.to_str().ok()),
        Some("https://console.example.org")
    );
    for origin in [
        "https://console.example.org/path",
        "https://console.example.org/?query",
        "https://user@console.example.org/",
        "file:///console",
        "https://console.example.org/\r\nInjected: yes",
    ] {
        assert!(
            matches!(
                request("wss://relay.example.org/", Some(origin)),
                Err(RelayError::Origin)
            ),
            "{origin}"
        );
    }
    Ok(())
}

#[test]
fn a_wss_relay_negotiates_post_quantum_key_exchange() {
    let server = trogon_std::tls::test_support::KeyExchangeRecorder::start();
    let endpoint = format!("wss://localhost:{}/", server.address().port());

    assert!(matches!(Transport::open(&endpoint, None), Err(RelayError::Handshake)));

    assert_eq!(server.next_group(), Some(rustls::NamedGroup::X25519MLKEM768));
}
