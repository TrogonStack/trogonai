use std::path::PathBuf;

use trogon_nats::{ClientCertificate, Location, NatsAuth, NatsTls};
use trogon_std::env::InMemoryEnv;

use super::{
    BOARD_NATS_CA, BOARD_NATS_CERT, BOARD_NATS_CREDS, BOARD_NATS_KEY, BOARD_NATS_URL, BoardNatsConnection,
    BoardNatsIdentity, BoardNatsSettingsError,
};

fn env(pairs: &[(&str, &str)]) -> InMemoryEnv {
    let env = InMemoryEnv::new();
    env.set(BOARD_NATS_URL, "tls://nats.example.invalid:4222");
    for (name, value) in pairs {
        env.set(*name, *value);
    }
    env
}

fn path(raw: &str) -> Location {
    Location::Path(PathBuf::from(raw))
}

fn client_certificate() -> ClientCertificate {
    ClientCertificate {
        cert: path("/run/nats/tls.crt"),
        key: path("/run/nats/tls.key"),
    }
}

#[test]
fn credentials_file_authenticates_over_required_tls() {
    let connection = BoardNatsConnection::from_env(&env(&[(BOARD_NATS_CREDS, "/run/nats/board.creds")])).unwrap();

    assert_eq!(
        connection.identity(),
        &BoardNatsIdentity::Credentials(path("/run/nats/board.creds"))
    );
    let config = connection.nats_config();
    assert!(matches!(config.auth, NatsAuth::Credentials(ref location) if *location == path("/run/nats/board.creds")));
    assert_eq!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: None,
            client_cert: None
        })
    );
}

#[test]
fn credentials_file_may_verify_the_server_with_a_private_ca() {
    let connection = BoardNatsConnection::from_env(&env(&[
        (BOARD_NATS_CREDS, "/run/nats/board.creds"),
        (BOARD_NATS_CA, "/run/nats/ca.crt"),
    ]))
    .unwrap();

    let config = connection.nats_config();
    assert!(matches!(config.auth, NatsAuth::Credentials(_)));
    assert_eq!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: Some(path("/run/nats/ca.crt")),
            client_cert: None
        })
    );
}

#[test]
fn client_certificate_authenticates_with_mutual_tls() {
    let connection = BoardNatsConnection::from_env(&env(&[
        (BOARD_NATS_CERT, "/run/nats/tls.crt"),
        (BOARD_NATS_KEY, "/run/nats/tls.key"),
        (BOARD_NATS_CA, "/run/nats/ca.crt"),
    ]))
    .unwrap();

    assert_eq!(
        connection.identity(),
        &BoardNatsIdentity::ClientCertificate(client_certificate())
    );
    let config = connection.nats_config();
    assert!(matches!(config.auth, NatsAuth::None));
    assert_eq!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: Some(path("/run/nats/ca.crt")),
            client_cert: Some(client_certificate())
        })
    );
}

#[test]
fn client_certificate_without_ca_trusts_the_system_roots() {
    let connection = BoardNatsConnection::from_env(&env(&[
        (BOARD_NATS_CERT, "file:///run/nats/tls.crt"),
        (BOARD_NATS_KEY, "/run/nats/tls.key"),
    ]))
    .unwrap();

    assert_eq!(
        connection.nats_config().tls,
        Ok(NatsTls::Enabled {
            ca: None,
            client_cert: Some(client_certificate())
        })
    );
}

#[test]
fn url_lists_every_server() {
    let env = env(&[(BOARD_NATS_CREDS, "/run/nats/board.creds")]);
    env.set(
        BOARD_NATS_URL,
        "tls://a.example.invalid:4222, tls://b.example.invalid:4222",
    );

    let connection = BoardNatsConnection::from_env(&env).unwrap();

    assert_eq!(
        connection.servers(),
        ["tls://a.example.invalid:4222", "tls://b.example.invalid:4222"]
    );
}

#[test]
fn blank_settings_count_as_unset() {
    let connection = BoardNatsConnection::from_env(&env(&[
        (BOARD_NATS_CREDS, "/run/nats/board.creds"),
        (BOARD_NATS_CERT, ""),
        (BOARD_NATS_KEY, " "),
        (BOARD_NATS_CA, ""),
    ]))
    .unwrap();

    assert_eq!(connection.nats_config().tls, Ok(NatsTls::default()));
}

#[test]
fn rejects_a_missing_url() {
    let env = env(&[(BOARD_NATS_CREDS, "/run/nats/board.creds")]);
    env.remove(BOARD_NATS_URL);

    assert_eq!(
        BoardNatsConnection::from_env(&env),
        Err(BoardNatsSettingsError::MissingUrl)
    );
}

#[test]
fn rejects_no_identity() {
    assert_eq!(
        BoardNatsConnection::from_env(&env(&[])),
        Err(BoardNatsSettingsError::MissingIdentity)
    );
}

#[test]
fn rejects_a_ca_without_an_identity() {
    assert_eq!(
        BoardNatsConnection::from_env(&env(&[(BOARD_NATS_CA, "/run/nats/ca.crt")])),
        Err(BoardNatsSettingsError::MissingIdentity)
    );
}

#[test]
fn rejects_credentials_alongside_a_client_certificate() {
    assert_eq!(
        BoardNatsConnection::from_env(&env(&[
            (BOARD_NATS_CREDS, "/run/nats/board.creds"),
            (BOARD_NATS_CERT, "/run/nats/tls.crt"),
            (BOARD_NATS_KEY, "/run/nats/tls.key"),
        ])),
        Err(BoardNatsSettingsError::ConflictingIdentities)
    );
}

#[test]
fn rejects_credentials_alongside_half_a_client_certificate() {
    assert_eq!(
        BoardNatsConnection::from_env(&env(&[
            (BOARD_NATS_CREDS, "/run/nats/board.creds"),
            (BOARD_NATS_KEY, "/run/nats/tls.key"),
        ])),
        Err(BoardNatsSettingsError::ConflictingIdentities)
    );
}

#[test]
fn rejects_a_certificate_without_its_key() {
    assert_eq!(
        BoardNatsConnection::from_env(&env(&[(BOARD_NATS_CERT, "/run/nats/tls.crt")])),
        Err(BoardNatsSettingsError::IncompleteClientCertificate {
            present: BOARD_NATS_CERT,
            missing: BOARD_NATS_KEY,
        })
    );
}

#[test]
fn rejects_a_key_without_its_certificate() {
    assert_eq!(
        BoardNatsConnection::from_env(&env(&[(BOARD_NATS_KEY, "/run/nats/tls.key")])),
        Err(BoardNatsSettingsError::IncompleteClientCertificate {
            present: BOARD_NATS_KEY,
            missing: BOARD_NATS_CERT,
        })
    );
}

#[test]
fn rejects_a_location_that_is_not_a_file() {
    assert_eq!(
        BoardNatsConnection::from_env(&env(&[(BOARD_NATS_CREDS, "vault://board/nats")])),
        Err(BoardNatsSettingsError::UnsupportedLocation {
            setting: BOARD_NATS_CREDS
        })
    );
}
