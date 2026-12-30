//! Offline validation for handoff journal operator configuration.
//!
//! These tests never dial NATS or open JetStream history.

use nkeys::{KeyPair, XKey};
use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::NatsAuth;
use trogon_secrets_client::{JournalLeasePermission, JournalLeaseStore, RuntimeService, ServiceXkey, TenantAccount};

use super::nats::broker_server_for_test;
use super::{HandoffJournalConfig, HandoffJournalConfigError, HandoffJournalHolder, HandoffJournalPins};

const URL: &str = "tls://nats.internal:4222";
const CA: &str = "/etc/trogon/nats-ca.pem";

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("fixture tenant")
}

fn service(id: &str) -> RuntimeService {
    RuntimeService::new(&RuntimeServiceId::new(id).unwrap()).unwrap()
}

fn pins() -> HandoffJournalPins {
    HandoffJournalPins {
        tenant: tenant(),
        primary_xkey: ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
        sender: service("sender"),
        recipient: service("recipient"),
        recovery_xkey: ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
    }
}

fn identity(creds: &str) -> String {
    format!(
        r#"url = "{URL}"
creds = "{creds}"
ca = "{CA}"
"#
    )
}

fn document() -> String {
    format!(
        r#"[sender.monitor]
{}
[sender.lease]
{}
[sender.storage]
{}
[recipient.monitor]
{}
[recipient.lease]
{}
[recipient.storage]
{}
[recovery.monitor]
{}
[recovery.lease]
{}
[recovery.storage]
{}
"#,
        identity("/run/secrets/sender-monitor.creds"),
        identity("/run/secrets/sender-lease.creds"),
        identity("/run/secrets/sender-storage.creds"),
        identity("/run/secrets/recipient-monitor.creds"),
        identity("/run/secrets/recipient-lease.creds"),
        identity("/run/secrets/recipient-storage.creds"),
        identity("/run/secrets/recovery-monitor.creds"),
        identity("/run/secrets/recovery-lease.creds"),
        identity("/run/secrets/recovery-storage.creds"),
    )
}

#[test]
fn parse_accepts_nine_dedicated_tls_identities_without_echoing_secrets() {
    let config = HandoffJournalConfig::parse(&document()).expect("valid document");
    assert!(matches!(config.sender.monitor.auth, NatsAuth::Credentials(_)));
    assert!(matches!(config.sender.lease.auth, NatsAuth::Credentials(_)));
    assert!(matches!(config.sender.storage.auth, NatsAuth::Credentials(_)));
    assert_eq!(config.sender.monitor.servers, [URL]);
    let shown = format!("{config:?}");
    assert!(!shown.contains("/run/secrets"));
    assert!(!shown.contains("nats.internal"));
    assert!(!shown.contains("tls://"));
    assert!(!shown.contains(".creds"));
}

#[test]
fn unknown_fields_and_incomplete_identities_are_refused() {
    assert!(matches!(
        HandoffJournalConfig::parse(&format!("{}\nextra = true\n", document())),
        Err(HandoffJournalConfigError::Parse)
    ));
    let missing_lease_creds = document().replace(
        "[sender.lease]\nurl = \"tls://nats.internal:4222\"\ncreds = \"/run/secrets/sender-lease.creds\"",
        "[sender.lease]\nurl = \"tls://nats.internal:4222\"",
    );
    assert!(matches!(
        HandoffJournalConfig::parse(&missing_lease_creds),
        Err(HandoffJournalConfigError::InvalidIdentity { role: "sender.lease" })
    ));
}

#[test]
fn identity_reuse_across_roles_is_refused() {
    let reused = document().replace(
        "/run/secrets/recipient-lease.creds",
        "/run/secrets/sender-monitor.creds",
    );
    assert!(matches!(
        HandoffJournalConfig::parse(&reused),
        Err(HandoffJournalConfigError::SharedCredentials)
    ));
}

#[test]
fn broker_server_requires_exact_tls_host_port() {
    assert!(matches!(broker_server_for_test(URL), Ok(server) if server == URL));
    for raw in [
        "",
        "nats://nats.internal:4222",
        "tls://nats.internal:4222,tls://other:4222",
        "tls://user@localhost:4222",
        "tls://nats.internal:4222/",
        "relative.creds",
    ] {
        assert!(
            matches!(
                broker_server_for_test(raw),
                Err(HandoffJournalConfigError::InvalidIdentity { .. })
            ),
            "{raw}"
        );
    }
}

#[test]
fn pins_derive_store_and_permission_and_refuse_recipient_reuse() {
    let pins = pins();
    let sender = pins.lease_for(HandoffJournalHolder::Sender).unwrap();
    let recipient = pins.lease_for(HandoffJournalHolder::Recipient).unwrap();
    let recovery = pins.lease_for(HandoffJournalHolder::Recovery).unwrap();
    assert_eq!(sender.store(), JournalLeaseStore::PrimaryCompletions);
    assert_eq!(recipient.store(), JournalLeaseStore::PrimaryCompletions);
    assert_eq!(recovery.store(), JournalLeaseStore::SenderRecoveries);
    assert_eq!(sender.permission(), JournalLeasePermission::Writer);
    assert_eq!(recipient.permission(), JournalLeasePermission::Writer);
    assert_eq!(recovery.permission(), JournalLeasePermission::Writer);
    assert_eq!(sender.runtime_service(), recovery.runtime_service());
    assert_ne!(sender.runtime_service(), recipient.runtime_service());

    assert_eq!(
        sender.service_xkey().public_key(),
        recipient.service_xkey().public_key()
    );
    assert_ne!(sender.service_xkey().public_key(), recovery.service_xkey().public_key());
    assert_ne!(
        HandoffJournalHolder::Sender.storage_inbox(),
        HandoffJournalHolder::Recipient.storage_inbox()
    );
    let shared = HandoffJournalPins {
        recipient: pins.sender.clone(),
        ..pins.clone()
    };
    assert!(matches!(shared.validate(), Err(HandoffJournalConfigError::Pins)));
    let shared_recovery = HandoffJournalPins {
        recovery_xkey: pins.primary_xkey.clone(),
        ..pins
    };
    assert!(matches!(
        shared_recovery.validate(),
        Err(HandoffJournalConfigError::Pins)
    ));
}

#[test]
fn holder_roles_pin_writer_stores() {
    assert_eq!(
        HandoffJournalHolder::Sender.store(),
        JournalLeaseStore::PrimaryCompletions
    );
    assert_eq!(
        HandoffJournalHolder::Recipient.store(),
        JournalLeaseStore::PrimaryCompletions
    );
    assert_eq!(
        HandoffJournalHolder::Recovery.store(),
        JournalLeaseStore::SenderRecoveries
    );
    assert!(HandoffJournalHolder::Sender.permission().allows_seal());
    assert!(HandoffJournalHolder::Recovery.permission().allows_seal());
}

#[test]
fn mutual_tls_identities_are_accepted_without_credential_files() {
    let document = document()
        .lines()
        .map(|line| match line.strip_prefix("creds = ") {
            Some(path) => format!(
                "client_cert = {}\nclient_key = {}",
                path.replace(".creds", ".crt"),
                path.replace(".creds", ".key")
            ),
            None => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let config = HandoffJournalConfig::parse(&document).expect("mtls document");
    assert!(matches!(config.sender.monitor.auth, NatsAuth::None));
    assert!(!format!("{config:?}").contains("/run/secrets"));
    let reused = document.replace("recipient-storage.key", "sender-monitor.key");
    assert!(matches!(
        HandoffJournalConfig::parse(&reused),
        Err(HandoffJournalConfigError::SharedCredentials)
    ));
}

#[tokio::test]
async fn storage_clients_use_their_own_authenticated_reply_inboxes() {
    use trogon_nats::{NatsTls, NatsToken, test_support::TlsJetStreamCluster};
    let mut users = Vec::new();
    let mut roles = Vec::new();
    for holder in ["sender", "recipient", "recovery"] {
        for role in ["monitor", "lease", "storage"] {
            let id = NatsToken::new(format!("{holder}-{role}")).unwrap();
            let permissions = if role == "storage" {
                serde_json::json!({"publish":["$JS.API.INFO"],"subscribe":[format!("_INBOX.{holder}-data.>")]})
            } else {
                serde_json::json!({"publish":[],"subscribe":[]})
            };
            users.push((id.clone(), permissions));
            roles.push((id, holder, role));
        }
    }
    let cluster = TlsJetStreamCluster::start(&users).await;
    let mut config = String::new();
    for (id, holder, role) in roles {
        let settings = cluster.config(&id).unwrap();
        let Ok(NatsTls::Enabled {
            ca: Some(ca),
            client_cert: Some(client),
        }) = settings.tls
        else {
            panic!("fixture requires mutual TLS");
        };
        config.push_str(&format!(
            r#"[{holder}.{role}]
url = "tls://{}"
ca = "{}"
client_cert = "{}"
client_key = "{}"
"#,
            settings.servers[0],
            ca.path().unwrap().display(),
            client.cert.path().unwrap().display(),
            client.key.path().unwrap().display()
        ));
    }
    let boot = super::HandoffJournalBoot::connect(HandoffJournalConfig::parse(&config).unwrap(), pins())
        .await
        .unwrap();
    let connections = boot.connections();
    for holder in [connections.sender, connections.recipient, connections.recovery] {
        assert_eq!(holder.lease.tenant(), boot.tenant());
        holder.storage.query_account().await.unwrap();
    }
}
