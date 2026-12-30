use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use nkeys::{KeyPair, XKey};
use trogon_nats::{NatsAuth, NatsTls};
use trogon_std::env::InMemoryEnv;
use trogon_std::fs::MemFs;

use super::*;
#[cfg(feature = "connector-authority")]
use crate::SessionLeaseBootConfig;
use crate::TenantAccount;
#[cfg(feature = "connector-authority")]
use crate::session_lease_boot_wire::{SessionLeaseBootWire, SessionLeaseNatsWire};
use wire::{JournalLeaseBootWire, JournalLeaseGrantWire, JournalLeaseNatsWire, JournalLeaseStoreWire};

const BOOT_FILE: &str = "/etc/trogon/journal-lease-boot.toml";
const PRIMARY_ISSUER_CREDS: &str = "/etc/trogon/journal-primary-issuer.creds";
const PRIMARY_MONITOR_CREDS: &str = "/etc/trogon/journal-primary-monitor.creds";
const PRIMARY_HISTORY_CREDS: &str = "/etc/trogon/journal-primary-history.creds";
const RECOVERY_ISSUER_CREDS: &str = "/etc/trogon/journal-recovery-issuer.creds";
const RECOVERY_MONITOR_CREDS: &str = "/etc/trogon/journal-recovery-monitor.creds";
const RECOVERY_HISTORY_CREDS: &str = "/etc/trogon/journal-recovery-history.creds";
const PRIMARY_XKEY_FILE: &str = "/run/secrets/journal-primary-xkey";
const RECOVERY_XKEY_FILE: &str = "/run/secrets/journal-recovery-xkey";
const PRIMARY_XKEY_VARIABLE: &str = "FAKE_JOURNAL_PRIMARY_XKEY_SEED";

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn private_seed() -> String {
    XKey::new().seed().unwrap()
}

fn authenticated_nats(url: &str, creds: &str) -> JournalLeaseNatsWire {
    JournalLeaseNatsWire {
        url: Some(url.to_owned()),
        creds: Some(creds.to_owned()),
        tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
        ..JournalLeaseNatsWire::default()
    }
}

fn grants(service: &str) -> Vec<JournalLeaseGrantWire> {
    vec![
        JournalLeaseGrantWire {
            service: service.to_owned(),
            operation: "seal".to_owned(),
        },
        JournalLeaseGrantWire {
            service: service.to_owned(),
            operation: "open".to_owned(),
        },
    ]
}

fn store_wire(creds: [&str; 3], seed_reference: &str, service: &str) -> JournalLeaseStoreWire {
    JournalLeaseStoreWire {
        capacity: Some(4),
        xkey_seed: Some(seed_reference.to_owned()),
        grants: grants(service),
        issuer_nats: authenticated_nats("nats://issuer.internal:4222", creds[0]),
        monitor_nats: authenticated_nats("nats://monitor.internal:4222", creds[1]),
        history_nats: authenticated_nats("nats://history.internal:4222", creds[2]),
    }
}

fn complete_wire(primary_seed: &str, recovery_seed: &str) -> JournalLeaseBootWire {
    JournalLeaseBootWire {
        primary_completions: store_wire(
            [PRIMARY_ISSUER_CREDS, PRIMARY_MONITOR_CREDS, PRIMARY_HISTORY_CREDS],
            primary_seed,
            "quinn",
        ),
        sender_recoveries: store_wire(
            [RECOVERY_ISSUER_CREDS, RECOVERY_MONITOR_CREDS, RECOVERY_HISTORY_CREDS],
            recovery_seed,
            "remy",
        ),
    }
}

fn files(primary_seed: &str, recovery_seed: &str) -> Arc<MemFs> {
    let fs = Arc::new(MemFs::new());
    fs.insert(PRIMARY_XKEY_FILE, format!("{primary_seed}\n"));
    fs.insert(RECOVERY_XKEY_FILE, format!("{recovery_seed}\n"));
    for path in [
        PRIMARY_ISSUER_CREDS,
        PRIMARY_MONITOR_CREDS,
        PRIMARY_HISTORY_CREDS,
        RECOVERY_ISSUER_CREDS,
        RECOVERY_MONITOR_CREDS,
        RECOVERY_HISTORY_CREDS,
    ] {
        fs.insert(path, format!("{path}\n"));
    }
    fs
}

fn boot_document(primary_seed: &str, recovery_seed: &str) -> String {
    format!(
        r#"
[primary_completions]
capacity = 4
xkey_seed = "{primary_seed}"

[[primary_completions.grants]]
service = "quinn"
operation = "seal"

[[primary_completions.grants]]
service = "quinn"
operation = "open"

[primary_completions.issuer_nats]
url = "nats://primary-issuer.internal:4222"
creds = "{PRIMARY_ISSUER_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"

[primary_completions.monitor_nats]
url = "nats://primary-monitor.internal:4222"
creds = "{PRIMARY_MONITOR_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"

[primary_completions.history_nats]
url = "nats://primary-history.internal:4222"
creds = "{PRIMARY_HISTORY_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"

[sender_recoveries]
capacity = 4
xkey_seed = "{recovery_seed}"

[[sender_recoveries.grants]]
service = "remy"
operation = "seal"

[[sender_recoveries.grants]]
service = "remy"
operation = "open"

[sender_recoveries.issuer_nats]
url = "nats://recovery-issuer.internal:4222"
creds = "{RECOVERY_ISSUER_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"

[sender_recoveries.monitor_nats]
url = "nats://recovery-monitor.internal:4222"
creds = "{RECOVERY_MONITOR_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"

[sender_recoveries.history_nats]
url = "nats://recovery-history.internal:4222"
creds = "{RECOVERY_HISTORY_CREDS}"
tls_ca = "/etc/trogon/nats-ca.pem"
"#
    )
}

#[test]
fn load_accepts_dedicated_tls_identities_private_xkeys_and_exact_grants() {
    let primary_seed = private_seed();
    let recovery_seed = private_seed();
    let expected_primary = XKey::from_seed(&primary_seed).unwrap().public_key();
    let expected_recovery = XKey::from_seed(&recovery_seed).unwrap().public_key();
    let fs = files(&primary_seed, &recovery_seed);
    fs.insert(
        BOOT_FILE,
        boot_document(
            &format!("file://{PRIMARY_XKEY_FILE}"),
            &format!("file://{RECOVERY_XKEY_FILE}"),
        ),
    );
    let tenant = tenant();

    let boot = JournalLeaseBootConfig::load(Path::new(BOOT_FILE), &tenant, fs.as_ref(), &InMemoryEnv::new()).unwrap();

    assert!(matches!(boot.primary_issuer_nats().auth, NatsAuth::Credentials(_)));
    assert!(matches!(boot.primary_monitor_nats().auth, NatsAuth::Credentials(_)));
    assert!(matches!(boot.primary_history_nats().auth, NatsAuth::Credentials(_)));
    assert!(matches!(boot.recovery_issuer_nats().auth, NatsAuth::Credentials(_)));
    assert!(matches!(boot.primary_issuer_nats().tls, Ok(NatsTls::Enabled { .. })));
    assert_eq!(
        boot.primary_issuer_nats().servers,
        ["nats://primary-issuer.internal:4222"]
    );
    assert_eq!(
        boot.recovery_history_nats().servers,
        ["nats://recovery-history.internal:4222"]
    );
    assert_eq!(boot.primary_public_key(), expected_primary);
    assert_eq!(boot.recovery_public_key(), expected_recovery);
    let shown = format!("{boot:?}");
    assert!(!shown.contains(&primary_seed));
    assert!(!shown.contains(&recovery_seed));
    assert!(!shown.contains("primary-issuer.internal"));
    assert!(!shown.contains("nats://"));
}

#[test]
fn environment_overrides_bind_dedicated_settings_without_release_or_session_defaults() {
    let primary_seed = private_seed();
    let recovery_seed = private_seed();
    let fs = files(&primary_seed, &recovery_seed);
    fs.insert(
        BOOT_FILE,
        boot_document("file:///ignored/primary", "file:///ignored/recovery"),
    );
    let env = InMemoryEnv::new();
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_ISSUER_NATS_URL",
        "nats://primary-issuer-env.internal:4222",
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_ISSUER_NATS_CREDS",
        PRIMARY_ISSUER_CREDS,
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_MONITOR_NATS_URL",
        "nats://primary-monitor-env.internal:4222",
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_MONITOR_NATS_CREDS",
        PRIMARY_MONITOR_CREDS,
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_HISTORY_NATS_URL",
        "nats://primary-history-env.internal:4222",
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_HISTORY_NATS_CREDS",
        PRIMARY_HISTORY_CREDS,
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_ISSUER_NATS_URL",
        "nats://recovery-issuer-env.internal:4222",
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_ISSUER_NATS_CREDS",
        RECOVERY_ISSUER_CREDS,
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_MONITOR_NATS_URL",
        "nats://recovery-monitor-env.internal:4222",
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_MONITOR_NATS_CREDS",
        RECOVERY_MONITOR_CREDS,
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_HISTORY_NATS_URL",
        "nats://recovery-history-env.internal:4222",
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_HISTORY_NATS_CREDS",
        RECOVERY_HISTORY_CREDS,
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_PRIMARY_XKEY_SEED",
        format!("file://{PRIMARY_XKEY_FILE}"),
    );
    env.set(
        "TROGON_SECRETS_JOURNAL_LEASE_RECOVERY_XKEY_SEED",
        format!("file://{RECOVERY_XKEY_FILE}"),
    );
    env.set("NATS_URL", "nats://release.internal:4222");
    env.set("NATS_CREDS", "/etc/trogon/release.creds");
    env.set("TROGON_SECRETS_XKEY_SEED", "file:///run/secrets/release-xkey");
    env.set(
        "TROGON_SECRETS_SESSION_LEASE_ISSUER_XKEY_SEED",
        "file:///run/secrets/session-xkey",
    );
    env.set("NATS_TLS_DISABLED", "true");

    let boot = JournalLeaseBootConfig::load(Path::new(BOOT_FILE), &tenant(), fs.as_ref(), &env).unwrap();
    assert_eq!(
        boot.primary_issuer_nats().servers,
        ["nats://primary-issuer-env.internal:4222"]
    );
    assert_eq!(
        boot.recovery_history_nats().servers,
        ["nats://recovery-history-env.internal:4222"]
    );
    assert!(matches!(boot.primary_issuer_nats().tls, Ok(NatsTls::Enabled { .. })));
}

#[test]
fn unauthenticated_identities_missing_urls_and_empty_grants_are_refused() {
    let primary_seed = private_seed();
    let recovery_seed = private_seed();
    let env = InMemoryEnv::new();
    let fs = files(&primary_seed, &recovery_seed);
    let tenant = tenant();
    let primary = format!("file://{PRIMARY_XKEY_FILE}");
    let recovery = format!("file://{RECOVERY_XKEY_FILE}");

    let mut missing_auth = complete_wire(&primary, &recovery);
    missing_auth.primary_completions.issuer_nats = JournalLeaseNatsWire {
        url: Some("nats://issuer.internal:4222".to_owned()),
        tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
        ..JournalLeaseNatsWire::default()
    };
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(missing_auth, &tenant, &env, fs.as_ref()),
        Err(JournalLeaseBootError::Nats(LeaseNatsError::Unauthenticated {
            role: "primary issuer"
        }))
    ));

    let mut missing_url = complete_wire(&primary, &recovery);
    missing_url.primary_completions.history_nats = JournalLeaseNatsWire {
        creds: Some(PRIMARY_HISTORY_CREDS.to_owned()),
        ..JournalLeaseNatsWire::default()
    };
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(missing_url, &tenant, &env, fs.as_ref()),
        Err(JournalLeaseBootError::Nats(LeaseNatsError::MissingNatsUrl {
            role: "primary history"
        }))
    ));

    let mut empty_grants = complete_wire(&primary, &recovery);
    empty_grants.sender_recoveries.grants.clear();
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(empty_grants, &tenant, &env, fs.as_ref()),
        Err(JournalLeaseBootError::EnabledWithoutGrants {
            store: "PROVIDER_SENDER_RECOVERIES"
        })
    ));
}

#[test]
fn public_only_keys_inline_secrets_shared_xkeys_and_wildcards_are_refused() {
    let env = InMemoryEnv::new();
    let fs = Arc::new(MemFs::new());
    for path in [
        PRIMARY_ISSUER_CREDS,
        PRIMARY_MONITOR_CREDS,
        PRIMARY_HISTORY_CREDS,
        RECOVERY_ISSUER_CREDS,
        RECOVERY_MONITOR_CREDS,
        RECOVERY_HISTORY_CREDS,
    ] {
        fs.insert(path, format!("{path}\n"));
    }
    let tenant = tenant();
    let recovery_seed = private_seed();
    fs.insert(RECOVERY_XKEY_FILE, format!("{recovery_seed}\n"));

    let public_only = XKey::new().public_key();
    fs.insert(PRIMARY_XKEY_FILE, format!("{public_only}\n"));
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(
            complete_wire(
                &format!("file://{PRIMARY_XKEY_FILE}"),
                &format!("file://{RECOVERY_XKEY_FILE}")
            ),
            &tenant,
            &env,
            fs.as_ref()
        ),
        Err(JournalLeaseBootError::NotAPrivateCurveSeed {
            role: "PROVIDER_PRIMARY_COMPLETIONS"
        })
    ));

    let primary_seed = private_seed();
    fs.insert(PRIMARY_XKEY_FILE, format!("{primary_seed}\n"));
    let inline = complete_wire(&primary_seed, &format!("file://{RECOVERY_XKEY_FILE}"));
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(inline, &tenant, &env, fs.as_ref()),
        Err(JournalLeaseBootError::SecretReference { .. })
    ));

    fs.insert(RECOVERY_XKEY_FILE, format!("{primary_seed}\n"));
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(
            complete_wire(
                &format!("file://{PRIMARY_XKEY_FILE}"),
                &format!("file://{RECOVERY_XKEY_FILE}")
            ),
            &tenant,
            &env,
            fs.as_ref()
        ),
        Err(JournalLeaseBootError::SharedJournalXkey)
    ));

    fs.insert(RECOVERY_XKEY_FILE, format!("{}\n", private_seed()));
    let mut wildcard = complete_wire(
        &format!("file://{PRIMARY_XKEY_FILE}"),
        &format!("file://{RECOVERY_XKEY_FILE}"),
    );
    wildcard.primary_completions.grants[0].service = "writer.*".to_owned();
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(wildcard, &tenant, &env, fs.as_ref()),
        Err(JournalLeaseBootError::Wildcard {
            store: "PROVIDER_PRIMARY_COMPLETIONS"
        })
    ));
}

#[test]
fn env_reference_loads_private_seeds_without_echoing_them() {
    let primary_seed = private_seed();
    let recovery_seed = private_seed();
    let expected_primary = XKey::from_seed(&primary_seed).unwrap().public_key();
    let fs = files(&primary_seed, &recovery_seed);
    let env = InMemoryEnv::new();
    env.set(PRIMARY_XKEY_VARIABLE, &primary_seed);

    let boot = JournalLeaseBootConfig::from_wire(
        complete_wire(
            &format!("env://{PRIMARY_XKEY_VARIABLE}"),
            &format!("file://{RECOVERY_XKEY_FILE}"),
        ),
        &tenant(),
        &env,
        fs.as_ref(),
    )
    .unwrap();
    assert_eq!(boot.primary_public_key(), expected_primary);
    let shown = format!("{boot:?}");
    assert!(!shown.contains(&primary_seed));
    assert!(!shown.contains("issuer.internal"));
}

#[test]
fn shared_credentials_across_roles_or_stores_are_refused() {
    let fs = files(&private_seed(), &private_seed());
    let primary = format!("file://{PRIMARY_XKEY_FILE}");
    let recovery = format!("file://{RECOVERY_XKEY_FILE}");
    let tenant = tenant();

    let mut shared_store = complete_wire(&primary, &recovery);
    shared_store.primary_completions.monitor_nats =
        authenticated_nats("nats://monitor.internal:4222", PRIMARY_ISSUER_CREDS);
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(shared_store, &tenant, &InMemoryEnv::new(), fs.as_ref()),
        Err(JournalLeaseBootError::SharedCredentials)
    ));

    let mut shared_across = complete_wire(&primary, &recovery);
    shared_across.sender_recoveries.history_nats =
        authenticated_nats("nats://history.internal:4222", PRIMARY_HISTORY_CREDS);
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(shared_across, &tenant, &InMemoryEnv::new(), fs.as_ref()),
        Err(JournalLeaseBootError::SharedCredentials)
    ));
}

#[test]
fn url_userinfo_is_refused_without_echoing_the_url() -> std::io::Result<()> {
    let fs = files(&private_seed(), &private_seed());
    let secret = "redaction-test-secret";
    let mut wire = complete_wire(
        &format!("file://{PRIMARY_XKEY_FILE}"),
        &format!("file://{RECOVERY_XKEY_FILE}"),
    );
    wire.primary_completions.issuer_nats = authenticated_nats(
        &format!("nats://issuer:{secret}@issuer:4222"),
        PRIMARY_ISSUER_CREDS,
    );
    let err = JournalLeaseBootConfig::from_wire(wire, &tenant(), &InMemoryEnv::new(), fs.as_ref()).unwrap_err();
    assert!(matches!(
        err,
        JournalLeaseBootError::Nats(LeaseNatsError::UrlUserinfo { role: "primary issuer" })
    ));
    assert!(!format!("{err:?}").contains(secret));
    let mut diagnostic = Vec::new();
    write!(diagnostic, "{err}")?;
    assert_eq!(
        diagnostic,
        b"journal lease primary issuer NATS url must not carry userinfo"
    );
    Ok(())
}

#[cfg(feature = "connector-authority")]
#[test]
fn release_and_session_credentials_cannot_double_as_journal_roles() {
    let primary_seed = private_seed();
    let recovery_seed = private_seed();
    let fs = files(&primary_seed, &recovery_seed);
    let boot = JournalLeaseBootConfig::from_wire(
        complete_wire(
            &format!("file://{PRIMARY_XKEY_FILE}"),
            &format!("file://{RECOVERY_XKEY_FILE}"),
        ),
        &tenant(),
        &InMemoryEnv::new(),
        fs.as_ref(),
    )
    .unwrap();

    for shared in [PRIMARY_ISSUER_CREDS, RECOVERY_HISTORY_CREDS] {
        let location = trogon_nats::Location::parse(&format!("file://{shared}")).unwrap();
        let release = trogon_nats::NatsConfig::new(
            vec!["nats://release.internal:4222".into()],
            NatsAuth::Credentials(location),
        );
        assert!(matches!(
            boot.require_separate_release(&release),
            Err(JournalLeaseBootError::SharedReleaseIdentity)
        ));
    }

    let session_fs = Arc::new(MemFs::new());
    let session_seed = private_seed();
    session_fs.insert("/run/secrets/session-lease-issuer-xkey", format!("{session_seed}\n"));
    session_fs.insert(PRIMARY_ISSUER_CREDS, "overlap\n");
    session_fs.insert("/etc/trogon/session-monitor.creds", "session-monitor\n");
    let session = SessionLeaseBootConfig::from_wire(
        SessionLeaseBootWire {
            issuer_nats: SessionLeaseNatsWire {
                url: Some("nats://session-issuer.internal:4222".to_owned()),
                creds: Some(PRIMARY_ISSUER_CREDS.to_owned()),
                tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
                ..SessionLeaseNatsWire::default()
            },
            monitor_nats: SessionLeaseNatsWire {
                url: Some("nats://session-monitor.internal:4222".to_owned()),
                creds: Some("/etc/trogon/session-monitor.creds".to_owned()),
                tls_ca: Some("/etc/trogon/nats-ca.pem".to_owned()),
                ..SessionLeaseNatsWire::default()
            },
            xkey_seed: Some("file:///run/secrets/session-lease-issuer-xkey".to_owned()),
        },
        &InMemoryEnv::new(),
        session_fs.as_ref(),
    )
    .unwrap();
    assert!(matches!(
        boot.require_separate_session(&session),
        Err(JournalLeaseBootError::SharedSessionIdentity)
    ));

    let release_key = XKey::from_seed(&primary_seed).unwrap();
    assert!(matches!(
        boot.require_separate_release_xkey(&release_key.public_key()),
        Err(JournalLeaseBootError::SharedReleaseXkey)
    ));

    let location = trogon_nats::Location::parse("/etc/trogon/release.creds").unwrap();
    let release = trogon_nats::NatsConfig::new(
        vec!["nats://release.internal:4222".into()],
        NatsAuth::Credentials(location),
    );
    boot.require_separate_release(&release).unwrap();
}

#[test]
fn grants_are_bounded_and_unique_per_service_operation_and_store() {
    let fs = files(&private_seed(), &private_seed());
    let env = InMemoryEnv::new();
    let account = tenant();
    let mut wire = complete_wire(
        &format!("file://{PRIMARY_XKEY_FILE}"),
        &format!("file://{RECOVERY_XKEY_FILE}"),
    );
    wire.sender_recoveries.grants = grants("quinn");
    let load = |wire| JournalLeaseBootConfig::from_wire(wire, &account, &env, fs.as_ref());
    load(wire.clone()).unwrap();
    wire.primary_completions.capacity = Some(1);
    assert!(matches!(
        load(wire.clone()),
        Err(JournalLeaseBootError::CapacityExceeded { .. })
    ));
    wire.primary_completions.capacity = Some(4);
    wire.primary_completions.grants.extend(grants("quinn"));
    assert!(matches!(load(wire), Err(JournalLeaseBootError::DuplicateGrant { .. })));
}
