use super::*;
use trogon_std::env::InMemoryEnv;

fn env_with(pairs: &[(&str, &str)]) -> InMemoryEnv {
    let env = InMemoryEnv::new();
    for (key, value) in pairs {
        env.set(*key, *value);
    }
    env
}

#[test]
fn loads_absolute_creds_under_enforced_tls() {
    let config = load(&env_with(&[
        (URL, "tls://operations.internal:4222"),
        (CREDS, "/etc/trogon/team-tool-reader.creds"),
    ]))
    .expect("dedicated credentials");
    assert_eq!(config.servers, vec!["tls://operations.internal:4222".to_owned()]);
    assert!(matches!(config.auth, NatsAuth::Credentials(Location::Path(ref path)) if path.is_absolute()));
    assert!(matches!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: None,
            client_cert: None
        })
    ));
}

#[test]
fn allows_nats_scheme_with_nkey_and_optional_ca() {
    let config = load(&env_with(&[
        (URL, "nats://operations.internal:4222"),
        (NKEY, "/etc/trogon/team-tool-reader.nk"),
        (CA, "file:///etc/trogon/operations-ca.pem"),
    ]))
    .expect("nkey identity");
    assert_eq!(config.servers, vec!["nats://operations.internal:4222".to_owned()]);
    assert!(matches!(config.auth, NatsAuth::NKey(_)));
    assert!(matches!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: Some(Location::Path(ref path)),
            client_cert: None
        }) if path.is_absolute()
    ));
}

#[test]
fn refuses_ambient_worker_credentials_as_authority() {
    let env = env_with(&[
        (URL, "tls://operations.internal:4222"),
        ("NATS_URL", "nats://worker.internal:4222"),
        ("NATS_CREDS", "/etc/trogon/worker.creds"),
        ("NATS_NKEY", "/etc/trogon/worker.nk"),
        ("NATS_CA", "/etc/trogon/worker-ca.pem"),
    ]);
    assert!(load(&env).is_err(), "ambient worker identity is not authority");
}

#[test]
fn requires_url_and_exactly_one_auth_method() {
    assert!(load(&InMemoryEnv::new()).is_err());
    for invalid in ["env://NATS_NKEY", "relative.nk"] {
        assert!(load(&env_with(&[(URL, "tls://operations.internal:4222"), (NKEY, invalid)])).is_err());
    }
    assert!(
        load(&env_with(&[
            (URL, "tls://operations.internal:4222"),
            (CREDS, "/etc/trogon/reader.creds"),
            (NKEY, "/etc/trogon/reader.nk"),
        ]))
        .is_err()
    );
    assert!(load(&env_with(&[(URL, "tls://operations.internal:4222")])).is_err());
    assert!(
        load(&env_with(&[
            (URL, "tls://operations.internal:4222"),
            (CREDS, "relative.creds"),
        ]))
        .is_err()
    );
}

#[test]
fn rejects_url_credentials_and_tls_disabling() {
    assert!(
        load(&env_with(&[
            (URL, "tls://reader@localhost:4222"),
            (CREDS, "/etc/trogon/reader.creds"),
        ]))
        .is_err()
    );
    assert!(
        load(&env_with(&[
            (URL, "nats://operations.internal:4222?query"),
            (CREDS, "/etc/trogon/reader.creds"),
        ]))
        .is_err()
    );
    assert!(
        load(&env_with(&[
            (URL, "http://operations.internal:4222"),
            (CREDS, "/etc/trogon/reader.creds"),
        ]))
        .is_err()
    );

    let env = env_with(&[
        (URL, "nats://operations.internal:4222"),
        (CREDS, "/etc/trogon/reader.creds"),
        (ENV_NATS_TLS_DISABLED, "1"),
    ]);
    assert!(load(&env).is_err());
}
