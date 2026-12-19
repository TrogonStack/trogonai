use trogon_std::env::InMemoryEnv;

use super::*;

#[test]
fn a_clean_environment_may_run_the_dev_gateway() {
    assert!(ensure_not_production(&InMemoryEnv::new()).is_ok());
}

#[test]
fn every_production_setting_stops_the_dev_gateway() {
    for name in PRODUCTION_SETTINGS {
        let env = InMemoryEnv::new();
        env.set(*name, "value");
        let error = ensure_not_production(&env).unwrap_err().to_string();
        assert!(error.contains(name), "{error}");
    }
}

#[test]
fn a_blank_production_setting_counts_as_unset() {
    let env = InMemoryEnv::new();
    env.set("BOARD_OIDC_ISSUER", "  ");
    assert!(ensure_not_production(&env).is_ok());
}

#[test]
fn only_loopback_listen_addresses_are_accepted() {
    for ok in ["127.0.0.1:8080", "127.0.0.2:0", "[::1]:8080"] {
        assert!(ensure_loopback_listen(ok.parse().unwrap()).is_ok(), "{ok}");
    }
    for refused in ["0.0.0.0:8080", "192.168.1.5:8080", "[::]:8080", "10.0.0.1:1"] {
        assert!(ensure_loopback_listen(refused.parse().unwrap()).is_err(), "{refused}");
    }
}

#[test]
fn only_loopback_nats_servers_are_accepted() {
    for ok in [
        "nats://127.0.0.1:4222",
        "127.0.0.1:34222",
        "nats://localhost:4222",
        "nats://[::1]:4222",
        "nats://127.0.0.1:4222, nats://localhost:4223",
    ] {
        assert!(ensure_loopback_nats(ok).is_ok(), "{ok}");
    }
    for refused in [
        "nats://nats.example.com:4222",
        "tls://10.0.0.5:4222",
        "nats://127.0.0.1:4222,nats://10.0.0.5:4222",
        "nats://127.0.0.1.example.com:4222",
        "",
    ] {
        assert!(ensure_loopback_nats(refused).is_err(), "{refused}");
    }
}

#[test]
fn a_generated_token_is_long_and_different_each_time() {
    let first = token_or_generate(None).unwrap();
    let second = token_or_generate(Some("  ".to_owned())).unwrap();
    assert!(first.len() >= MIN_TOKEN_LEN && second.len() >= MIN_TOKEN_LEN);
    assert_ne!(first, second);
}

#[test]
fn a_supplied_token_must_be_long_and_printable() {
    assert_eq!(
        token_or_generate(Some("a-long-enough-token".into())).unwrap(),
        "a-long-enough-token"
    );
    assert!(token_or_generate(Some("short".into())).is_err());
    assert!(token_or_generate(Some("a token with spaces in it".into())).is_err());
}

#[test]
fn a_board_id_has_the_shape_the_gateway_accepts() {
    let id = new_board_id();
    assert!(board_runtime::board_id(&id).is_ok(), "{id}");
}
