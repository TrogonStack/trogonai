//! Validation coverage for approval-publisher identity inputs.
//!
//! These tests never dial NATS or open JetStream history.

use std::ffi::OsStr;
use std::path::Path;

use nkeys::KeyPair;
use trogon_model_access::provider_connection::validation::session::ApprovalRole;
use trogon_nats::{DottedNatsToken, NatsAuth, NatsTls};
use trogon_secrets_client::TenantAccount;

use super::super::SessionApprovalError;
use super::{Identity, absolute_file, broker_server, publisher_identity, refuse_tls_disabled_value, require_publisher};

const CREDS: &str = "/run/secrets/launch.creds";
const CA: &str = "/etc/trogon/nats-ca.pem";
const URL: &str = "tls://nats.internal:4222";

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("fixture tenant")
}

#[test]
fn broker_server_accepts_exact_tls_host_port() {
    assert!(matches!(broker_server(URL), Ok(server) if server == URL));
    assert!(matches!(
        broker_server("tls://127.0.0.1:4222"),
        Ok(server) if server == "tls://127.0.0.1:4222"
    ));
    assert!(matches!(
        broker_server("tls://[::1]:4222"),
        Ok(server) if server == "tls://[::1]:4222"
    ));
}

#[test]
fn broker_server_rejects_non_tls_schemes_and_lists() {
    for raw in [
        "",
        "nats://nats.internal:4222",
        "tls://nats.internal:4222,tls://other:4222",
        "TLS://nats.internal:4222",
        "tls://nats.internal",
        "tls://nats.internal:0",
        "tls://nats.internal:4222/",
        "tls://nats.internal:4222/path",
        "tls://nats.internal:4222?q=1",
        "tls://nats.internal:4222#frag",
        "tls://user@localhost:4222",
        "tls://user:secret@localhost:4222",
        "tls://:4222",
        "tls://nats.internal:",
        "not a url",
    ] {
        assert!(
            matches!(broker_server(raw), Err(SessionApprovalError::InvalidIdentity)),
            "{raw}"
        );
    }
}

#[test]
fn absolute_file_requires_a_non_empty_absolute_path() {
    assert!(matches!(absolute_file(Path::new(CREDS)), Ok(path) if path == Path::new(CREDS)));
    assert!(matches!(absolute_file(Path::new(CA)), Ok(path) if path == Path::new(CA)));
    for path in [
        "",
        "relative.creds",
        "file:///run/secrets/launch.creds",
        "env://NATS_CREDS",
    ] {
        assert!(
            matches!(
                absolute_file(Path::new(path)),
                Err(SessionApprovalError::InvalidIdentity)
            ),
            "{path}"
        );
    }
}

#[test]
fn publishers_exclude_the_read_only_role() {
    for role in [
        ApprovalRole::Launch,
        ApprovalRole::Primary,
        ApprovalRole::Source,
        ApprovalRole::Turn,
        ApprovalRole::Scheduler,
        ApprovalRole::ExitObserver,
    ] {
        assert!(require_publisher(role).is_ok(), "{role:?}");
    }
    assert!(matches!(
        require_publisher(ApprovalRole::ReadOnly),
        Err(SessionApprovalError::InvalidIdentity)
    ));
}

#[test]
fn publisher_identity_builds_forced_tls_creds_and_exact_inbox() {
    let tenant = tenant();
    let Ok((config, inbox)) = publisher_identity(
        URL,
        Identity::Credentials(Path::new(CREDS)),
        Some(Path::new(CA)),
        &tenant,
        ApprovalRole::Launch,
    ) else {
        panic!("publisher identity should accept an absolute launch credential");
    };
    assert_eq!(config.servers, vec![URL.to_owned()]);
    assert!(matches!(config.auth, NatsAuth::Credentials(_)));
    assert!(matches!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: Some(_),
            client_cert: None,
        })
    ));
    let expected =
        DottedNatsToken::new(format!("_INBOX.{}.approvals.launch", tenant.as_str())).expect("fixture inbox prefix");
    assert_eq!(inbox.as_str(), expected.as_str());
}

#[test]
fn publisher_identity_rejects_reader_and_relative_paths() {
    let tenant = tenant();
    assert!(matches!(
        publisher_identity(
            URL,
            Identity::Credentials(Path::new(CREDS)),
            None,
            &tenant,
            ApprovalRole::ReadOnly
        ),
        Err(SessionApprovalError::InvalidIdentity)
    ));
    assert!(matches!(
        publisher_identity(
            URL,
            Identity::Credentials(Path::new("launch.creds")),
            None,
            &tenant,
            ApprovalRole::Primary
        ),
        Err(SessionApprovalError::InvalidIdentity)
    ));
    assert!(matches!(
        publisher_identity(
            URL,
            Identity::Credentials(Path::new(CREDS)),
            Some(Path::new("ca.pem")),
            &tenant,
            ApprovalRole::Primary
        ),
        Err(SessionApprovalError::InvalidIdentity)
    ));
    assert!(matches!(
        publisher_identity(
            "nats://nats.internal:4222",
            Identity::Credentials(Path::new(CREDS)),
            None,
            &tenant,
            ApprovalRole::Primary
        ),
        Err(SessionApprovalError::InvalidIdentity)
    ));
}

#[test]
fn ambient_nats_tls_disabled_values_are_refused() {
    assert!(refuse_tls_disabled_value(None).is_ok());
    assert!(refuse_tls_disabled_value(Some(OsStr::new(""))).is_ok());
    for value in ["true", "1", "yes", "FALSE", "off"] {
        assert!(
            matches!(
                refuse_tls_disabled_value(Some(OsStr::new(value))),
                Err(SessionApprovalError::InvalidIdentity)
            ),
            "{value}"
        );
    }
}
