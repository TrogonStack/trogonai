use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use nkeys::XKey;
use trogon_nats::{NatsAuth, NatsTls};
use trogon_std::env::InMemoryEnv;
use trogon_std::fs::MemFs;

use super::*;
use crate::session_lease_boot_wire::{SessionLeaseBootWire, SessionLeaseNatsWire};

const BOOT_FILE: &str = "/etc/trogon/session-lease-boot.toml";
const ISSUER_CREDS: &str = "/etc/trogon/session-lease-issuer.creds";
const MONITOR_CREDS: &str = "/etc/trogon/session-lease-monitor.creds";
const XKEY_FILE: &str = "/run/secrets/session-lease-issuer-xkey";
const XKEY_VARIABLE: &str = "FAKE_SESSION_LEASE_ISSUER_XKEY_SEED";

fn private_seed() -> String {
    XKey::new().seed().unwrap()
}

fn authenticated_nats(url: &str, creds: &str) -> SessionLeaseNatsWire {
    SessionLeaseNatsWire {
        url: Some(url.to_owned()),
        creds: Some(creds.to_owned()),
        tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
        ..SessionLeaseNatsWire::default()
    }
}

fn complete_wire(seed_reference: &str) -> SessionLeaseBootWire {
    SessionLeaseBootWire {
        issuer_nats: authenticated_nats("nats://issuer.internal:4222", ISSUER_CREDS),
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(seed_reference.to_owned()),
    }
}

fn files(seed: &str) -> Arc<MemFs> {
    let fs = Arc::new(MemFs::new());
    fs.insert(XKEY_FILE, format!("{seed}\n"));
    fs.insert(ISSUER_CREDS, "issuer-creds\n");
    fs.insert(MONITOR_CREDS, "monitor-creds\n");
    fs
}

fn boot_document(seed_reference: &str) -> String {
    format!(
        r#"xkey_seed = "{seed_reference}"

[issuer_nats]
url = "nats://issuer.internal:4222"
creds = "{ISSUER_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"

[monitor_nats]
url = "nats://monitor.internal:4222"
creds = "{MONITOR_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"
"#
    )
}

#[test]
fn load_accepts_dedicated_tls_identities_and_a_private_issuer_xkey() {
    let seed = private_seed();
    let expected_public = XKey::from_seed(&seed).unwrap().public_key();
    let fs = files(&seed);
    fs.insert(BOOT_FILE, boot_document(&format!("file://{XKEY_FILE}")));

    let boot = SessionLeaseBootConfig::load(Path::new(BOOT_FILE), fs.as_ref(), &InMemoryEnv::new()).unwrap();

    assert!(matches!(boot.issuer_nats().auth, NatsAuth::Credentials(_)));
    assert!(matches!(boot.monitor_nats().auth, NatsAuth::Credentials(_)));
    assert!(matches!(boot.issuer_nats().tls, Ok(NatsTls::Enabled { .. })));
    assert!(matches!(boot.monitor_nats().tls, Ok(NatsTls::Enabled { .. })));
    assert_eq!(boot.issuer_nats().servers, ["nats://issuer.internal:4222"]);
    assert_eq!(boot.monitor_nats().servers, ["nats://monitor.internal:4222"]);
    assert_eq!(boot.issuer_public_key(), expected_public);
    let shown = format!("{boot:?}");
    assert!(!shown.contains(&seed));
    assert!(!shown.contains("issuer.internal"));
    assert!(!shown.contains("monitor.internal"));
    assert!(!shown.contains("nats://"));
}

#[test]
fn environment_overrides_bind_dedicated_settings_without_release_nats_defaults() {
    let seed = private_seed();
    let fs = files(&seed);
    fs.insert(
        BOOT_FILE,
        r#"xkey_seed = "file:///ignored/xkey"

[issuer_nats]
url = "nats://ignored-issuer:4222"
creds = "/ignored/issuer.creds"

[monitor_nats]
url = "nats://ignored-monitor:4222"
creds = "/ignored/monitor.creds"
"#,
    );
    let env = InMemoryEnv::new();
    env.set(
        "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_URL",
        "nats://issuer-env.internal:4222",
    );
    env.set("TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_CREDS", ISSUER_CREDS);
    env.set(
        "TROGON_SECRETS_SESSION_LEASE_ISSUER_NATS_TLS_CA",
        "/etc/trogon/issuer-ca.pem",
    );
    env.set(
        "TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_URL",
        "nats://monitor-env.internal:4222",
    );
    env.set("TROGON_SECRETS_SESSION_LEASE_MONITOR_NATS_CREDS", MONITOR_CREDS);
    env.set(
        "TROGON_SECRETS_SESSION_LEASE_ISSUER_XKEY_SEED",
        format!("file://{XKEY_FILE}"),
    );
    // Shared release settings must not be consulted for dedicated boot.
    env.set("NATS_URL", "nats://release.internal:4222");
    env.set("NATS_CREDS", "/etc/trogon/release.creds");
    env.set("TROGON_SECRETS_XKEY_SEED", "file:///run/secrets/release-xkey");
    env.set("NATS_TLS_DISABLED", "true");

    let boot = SessionLeaseBootConfig::load(Path::new(BOOT_FILE), fs.as_ref(), &env).unwrap();
    assert_eq!(boot.issuer_nats().servers, ["nats://issuer-env.internal:4222"]);
    assert_eq!(boot.monitor_nats().servers, ["nats://monitor-env.internal:4222"]);
    assert!(matches!(boot.issuer_nats().tls, Ok(NatsTls::Enabled { .. })));
    assert!(matches!(boot.issuer_nats().auth, NatsAuth::Credentials(_)));
    let shown = format!("{boot:?}");
    assert!(!shown.contains("issuer-env.internal"));
    assert!(!shown.contains("monitor-env.internal"));
}

#[test]
fn unauthenticated_identities_and_missing_urls_are_refused() {
    let seed = private_seed();
    let env = InMemoryEnv::new();
    let fs = files(&seed);

    let missing_auth = SessionLeaseBootWire {
        issuer_nats: SessionLeaseNatsWire {
            url: Some("nats://issuer.internal:4222".to_owned()),
            tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
            ..SessionLeaseNatsWire::default()
        },
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(missing_auth, &env, fs.as_ref()),
        Err(SessionLeaseBootError::Unauthenticated { role: "issuer" })
    ));

    let missing_url = SessionLeaseBootWire {
        issuer_nats: SessionLeaseNatsWire {
            creds: Some(ISSUER_CREDS.to_owned()),
            ..SessionLeaseNatsWire::default()
        },
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(missing_url, &env, fs.as_ref()),
        Err(SessionLeaseBootError::MissingNatsUrl { role: "issuer" })
    ));
}

#[test]
fn public_only_keys_inline_secrets_and_release_xkey_defaults_are_refused() {
    let env = InMemoryEnv::new();
    let fs = Arc::new(MemFs::new());
    fs.insert(ISSUER_CREDS, "issuer-creds\n");
    fs.insert(MONITOR_CREDS, "monitor-creds\n");

    let public_only = XKey::new().public_key();
    fs.insert(XKEY_FILE, format!("{public_only}\n"));
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(complete_wire(&format!("file://{XKEY_FILE}")), &env, fs.as_ref()),
        Err(SessionLeaseBootError::NotAPrivateCurveSeed)
    ));

    let inline = complete_wire(&private_seed());
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(inline, &env, fs.as_ref()),
        Err(SessionLeaseBootError::SecretReference { .. })
    ));

    let missing = SessionLeaseBootWire {
        issuer_nats: authenticated_nats("nats://issuer.internal:4222", ISSUER_CREDS),
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: None,
    };
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(missing, &env, fs.as_ref()),
        Err(SessionLeaseBootError::MissingXkeySeed)
    ));
}

#[test]
fn env_reference_loads_the_private_seed_without_echoing_it() {
    let seed = private_seed();
    let expected_public = XKey::from_seed(&seed).unwrap().public_key();
    let fs = files(&seed);
    let env = InMemoryEnv::new();
    env.set(XKEY_VARIABLE, &seed);

    let boot =
        SessionLeaseBootConfig::from_wire(complete_wire(&format!("env://{XKEY_VARIABLE}")), &env, fs.as_ref()).unwrap();
    assert_eq!(boot.issuer_public_key(), expected_public);
    let shown = format!("{boot:?}");
    assert!(!shown.contains(&seed));
    assert!(!shown.contains("issuer.internal"));
    let (_issuer, _monitor, key) = boot.into_parts();
    assert_eq!(key.public_key(), expected_public);
}

#[test]
fn incomplete_client_certificates_fail_closed() {
    let seed = private_seed();
    let fs = files(&seed);
    let wire = SessionLeaseBootWire {
        issuer_nats: SessionLeaseNatsWire {
            url: Some("nats://issuer.internal:4222".to_owned()),
            creds: Some(ISSUER_CREDS.to_owned()),
            tls_cert: Some("/etc/trogon/issuer.crt".to_owned()),
            ..SessionLeaseNatsWire::default()
        },
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(wire, &InMemoryEnv::new(), fs.as_ref()),
        Err(SessionLeaseBootError::IncompleteClientCertificate { role: "issuer", .. })
    ));
}

#[test]
fn ambiguous_auth_methods_are_refused() {
    let seed = private_seed();
    let fs = files(&seed);
    let wire = SessionLeaseBootWire {
        issuer_nats: SessionLeaseNatsWire {
            url: Some("nats://issuer.internal:4222".to_owned()),
            creds: Some(ISSUER_CREDS.to_owned()),
            token: Some("file:///run/secrets/issuer-token".to_owned()),
            tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
            ..SessionLeaseNatsWire::default()
        },
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(wire, &InMemoryEnv::new(), fs.as_ref()),
        Err(SessionLeaseBootError::AmbiguousAuth { role: "issuer" })
    ));
}

#[test]
fn user_without_password_is_not_treated_as_a_token() {
    let seed = private_seed();
    let fs = files(&seed);
    let wire = SessionLeaseBootWire {
        issuer_nats: SessionLeaseNatsWire {
            url: Some("nats://issuer.internal:4222".to_owned()),
            user: Some("issuer-only".to_owned()),
            tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
            ..SessionLeaseNatsWire::default()
        },
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(wire, &InMemoryEnv::new(), fs.as_ref()),
        Err(SessionLeaseBootError::UserWithoutPassword { role: "issuer" })
    ));
}

#[test]
fn shared_issuer_and_monitor_credentials_are_refused() {
    let seed = private_seed();
    let fs = files(&seed);
    let wire = SessionLeaseBootWire {
        issuer_nats: authenticated_nats("nats://issuer.internal:4222", ISSUER_CREDS),
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", ISSUER_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    assert!(matches!(
        SessionLeaseBootConfig::from_wire(wire, &InMemoryEnv::new(), fs.as_ref()),
        Err(SessionLeaseBootError::SharedCredentials)
    ));
}

#[test]
fn url_userinfo_is_refused_without_echoing_the_url() -> std::io::Result<()> {
    let seed = private_seed();
    let fs = files(&seed);
    let secret = "redaction-test-secret";
    let wire = SessionLeaseBootWire {
        issuer_nats: authenticated_nats(&format!("nats://issuer:{secret}@issuer.internal:4222"), ISSUER_CREDS),
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    let err = SessionLeaseBootConfig::from_wire(wire, &InMemoryEnv::new(), fs.as_ref()).unwrap_err();
    assert!(matches!(err, SessionLeaseBootError::UrlUserinfo { role: "issuer" }));
    let shown = format!("{err:?}");
    assert!(!shown.contains(secret));
    let mut diagnostic = Vec::new();
    write!(diagnostic, "{err}")?;
    assert_eq!(diagnostic, b"session lease issuer NATS url must not carry userinfo");
    Ok(())
}

#[test]
fn file_inline_nats_secrets_are_refused() {
    let seed = private_seed();
    let fs = files(&seed);
    let wire = SessionLeaseBootWire {
        issuer_nats: SessionLeaseNatsWire {
            url: Some("nats://issuer.internal:4222".to_owned()),
            token: Some("inline-token-secret".to_owned()),
            tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
            ..SessionLeaseNatsWire::default()
        },
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", MONITOR_CREDS),
        xkey_seed: Some(format!("file://{XKEY_FILE}")),
    };
    let err = SessionLeaseBootConfig::from_wire(wire, &InMemoryEnv::new(), fs.as_ref()).unwrap_err();
    assert!(matches!(err, SessionLeaseBootError::SecretReference { .. }));
    assert!(!format!("{err}").contains("inline-token-secret"));
    assert!(!format!("{err:?}").contains("inline-token-secret"));
}

#[cfg(feature = "connector-authority")]
#[test]
fn release_credentials_cannot_double_as_either_lease_role() {
    let fs = files(&private_seed());
    let boot = SessionLeaseBootConfig::from_wire(
        complete_wire(&format!("file://{XKEY_FILE}")),
        &InMemoryEnv::new(),
        fs.as_ref(),
    )
    .unwrap();
    for shared in [ISSUER_CREDS, MONITOR_CREDS] {
        let location = trogon_nats::Location::parse(&format!("file://{shared}")).unwrap();
        let release = NatsConfig::new(
            vec!["nats://release.internal:4222".into()],
            NatsAuth::Credentials(location),
        );
        assert!(matches!(
            boot.require_separate_release(&release),
            Err(SessionLeaseBootError::SharedReleaseIdentity)
        ));
    }
    let location = trogon_nats::Location::parse("/etc/trogon/release.creds").unwrap();
    let release = NatsConfig::new(
        vec!["nats://release.internal:4222".into()],
        NatsAuth::Credentials(location),
    );
    boot.require_separate_release(&release).unwrap();
}
