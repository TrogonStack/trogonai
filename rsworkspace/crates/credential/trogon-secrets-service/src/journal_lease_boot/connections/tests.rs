use nkeys::{KeyPair, XKey};
use serde_json::json;
use trogon_nats::{NatsTls, NatsToken, test_support::TlsJetStreamCluster};
use trogon_std::{env::InMemoryEnv, fs::MemFs};

use super::*;
use crate::TenantAccount;
use crate::journal_lease_boot::wire::{
    JournalLeaseBootWire, JournalLeaseGrantWire, JournalLeaseNatsWire, JournalLeaseStoreWire,
};

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn mapped_role(config: &NatsConfig) -> JournalLeaseNatsWire {
    let Ok(NatsTls::Enabled {
        ca: Some(ca),
        client_cert: Some(cert),
    }) = &config.tls
    else {
        panic!("cluster must map each client certificate to a role");
    };
    JournalLeaseNatsWire {
        url: Some(config.servers.join(",")),
        tls_ca: Some(ca.path().unwrap().display().to_string()),
        tls_cert: Some(cert.cert.path().unwrap().display().to_string()),
        tls_key: Some(cert.key.path().unwrap().display().to_string()),
        ..Default::default()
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

fn store_wire(
    issuer: &NatsConfig,
    monitor: &NatsConfig,
    history: &NatsConfig,
    xkey_path: &str,
    service: &str,
) -> JournalLeaseStoreWire {
    JournalLeaseStoreWire {
        capacity: Some(4),
        xkey_seed: Some(format!("file://{xkey_path}")),
        grants: grants(service),
        issuer_nats: mapped_role(issuer),
        monitor_nats: mapped_role(monitor),
        history_nats: mapped_role(history),
    }
}

#[tokio::test]
async fn boot_connections_receive_only_on_their_own_scoped_inboxes() {
    let roles = [
        ("primary-issuer", "_INBOX.journal.primary.issuer.>"),
        ("primary-monitor", "_INBOX.journal.primary.monitor.>"),
        ("primary-history", "_INBOX.journal.primary.history.>"),
        ("recovery-issuer", "_INBOX.journal.recovery.issuer.>"),
        ("recovery-monitor", "_INBOX.journal.recovery.monitor.>"),
        ("recovery-history", "_INBOX.journal.recovery.history.>"),
    ];
    let users: Vec<_> = roles
        .iter()
        .map(|(name, subscribe)| {
            (
                NatsToken::new(*name).unwrap(),
                json!({"publish": ["$JS.API.INFO"], "subscribe": [subscribe]}),
            )
        })
        .collect();
    let cluster = TlsJetStreamCluster::start(&users).await;

    let fs = MemFs::new();
    let env = InMemoryEnv::new();
    fs.insert("/run/primary", XKey::new().seed().unwrap());
    fs.insert("/run/recovery", XKey::new().seed().unwrap());

    let configs: Vec<_> = roles
        .iter()
        .map(|(name, _)| cluster.config(&NatsToken::new(*name).unwrap()).unwrap())
        .collect();

    let wire = JournalLeaseBootWire {
        primary_completions: store_wire(&configs[0], &configs[1], &configs[2], "/run/primary", "quinn"),
        sender_recoveries: store_wire(&configs[3], &configs[4], &configs[5], "/run/recovery", "remy"),
    };
    let mut shared = wire.clone();
    shared.primary_completions.monitor_nats.tls_key = shared.primary_completions.issuer_nats.tls_key.clone();
    assert!(matches!(
        JournalLeaseBootConfig::from_wire(shared, &tenant(), &env, &fs),
        Err(JournalLeaseBootError::SharedCredentials)
    ));

    let boot = JournalLeaseBootConfig::from_wire(wire, &tenant(), &env, &fs).unwrap();
    let connected = boot.connect().await.unwrap();
    for (client, prefix) in [
        (connected.primary.issue, "_INBOX.journal.primary.issuer."),
        (connected.primary.monitor, "_INBOX.journal.primary.monitor."),
        (connected.primary.history, "_INBOX.journal.primary.history."),
        (connected.recoveries.issue, "_INBOX.journal.recovery.issuer."),
        (connected.recoveries.monitor, "_INBOX.journal.recovery.monitor."),
        (connected.recoveries.history, "_INBOX.journal.recovery.history."),
    ] {
        assert!(client.new_inbox().starts_with(prefix));
        async_nats::jetstream::new(client).query_account().await.unwrap();
    }
}
