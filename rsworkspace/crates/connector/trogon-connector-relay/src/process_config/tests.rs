use super::*;

#[test]
fn broker_seed_and_nats_ca_paths_are_relative_to_the_configuration() {
    let endpoint: NatsEndpoint = serde_json::from_value(serde_json::json!({
        "servers": ["tls://nats.example:4222"],
        "authentication": {"type": "nkey_file", "path": "broker.seed"},
        "tls": {"type": "tls", "ca": "broker-ca.pem"}
    }))
    .unwrap();
    let config = endpoint.into_native(Path::new("configuration")).unwrap();
    assert!(
        matches!(config.auth, NatsAuth::NKey(NKeySeed::File(Location::Path(path)))
        if path == Path::new("configuration/broker.seed"))
    );
    assert!(
        matches!(config.tls, Ok(NatsTls::Enabled { ca: Some(Location::Path(path)), .. })
        if path == Path::new("configuration/broker-ca.pem"))
    );
}

#[test]
fn nats_inline_authentication_is_refused() {
    let endpoint: NatsEndpoint = serde_json::from_value(serde_json::json!({
        "servers": ["nats://inline-identity@nats.example:4222"],
        "authentication": {"type": "nkey_file", "path": "broker.seed"}
    }))
    .unwrap();
    assert!(endpoint.into_native(Path::new("configuration")).is_err());
}

#[test]
fn anonymous_fixture_nats_is_loopback_only() {
    let endpoint: NatsEndpoint = serde_json::from_value(serde_json::json!({
        "servers": ["nats://nats.example:4222"],
        "authentication": {"type": "anonymous_loopback"},
        "tls": {"type": "plaintext"}
    }))
    .unwrap();
    assert!(endpoint.into_native(Path::new("configuration")).is_err());
}

#[test]
fn non_loopback_tls_requires_an_explicit_trust_boundary() {
    let tls: ListenerTls = serde_json::from_value(serde_json::json!({
        "certificate_chain": "relay.pem",
        "private_key": "relay-key.pem"
    }))
    .unwrap();
    assert!(
        tls.files("0.0.0.0:443".parse().unwrap(), Path::new("configuration"))
            .is_err()
    );
}
