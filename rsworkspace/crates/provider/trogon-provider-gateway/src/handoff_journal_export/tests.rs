#![allow(clippy::unwrap_used)]

use nkeys::KeyPair;
use serde_json::Value;
use trogon_credential_domain::RuntimeServiceId;
use trogon_decider_nats::require_protected_history;
use trogon_model_access::provider_connection::validation::session::{
    PRIMARY_COMPLETIONS_STREAM, SENDER_RECOVERY_STREAM, primary_completion_subjects, sender_recovery_subjects,
};
use trogon_secrets_client::{
    JournalLeaseOperation, JournalLeaseStore, RuntimeService, TenantAccount, journal_lease_inbox_prefix,
    journal_lease_subject,
};

use super::constants::{
    INVALIDATION_STREAM, JOURNAL_STREAM_REPLICAS, MONITOR_INBOX_PREFIX, RECIPIENT_STORAGE_INBOX_PREFIX,
    RECOVERY_STORAGE_INBOX_PREFIX, SENDER_STORAGE_INBOX_PREFIX,
};
use super::{Args, Command, ExportError, HolderKind, RoleKind, StoreKind, render, stream_config};

fn account() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn stream_args(tenant: &TenantAccount, store: StoreKind) -> Args {
    Args {
        tenant: tenant.as_str().to_owned(),
        command: Command::Stream { store },
    }
}

fn grants_args(tenant: &TenantAccount, holder: HolderKind, role: RoleKind, service: Option<&str>) -> Args {
    Args {
        tenant: tenant.as_str().to_owned(),
        command: Command::Grants {
            holder,
            role,
            service: service.map(str::to_owned),
        },
    }
}

fn json(args: &Args) -> Value {
    serde_json::from_slice(&render(args).unwrap()).unwrap()
}

#[test]
fn invalid_tenant_fails_closed_without_echoing_input() {
    let user = KeyPair::new_user().public_key();
    for tenant in ["", "not-a-tenant", "secret-value", user.as_str()] {
        let error = render(&stream_args_raw(tenant, StoreKind::Primary)).unwrap_err();
        assert!(matches!(error, ExportError::InvalidTenant));
        assert_eq!(error.to_string(), "invalid tenant account");
        assert_eq!(format!("{error:?}"), "InvalidTenant");
    }
}

fn stream_args_raw(tenant: &str, store: StoreKind) -> Args {
    Args {
        tenant: tenant.to_owned(),
        command: Command::Stream { store },
    }
}

#[test]
fn primary_and_recovery_streams_are_protected_file_replicas() {
    let tenant = account();
    for (store, name, subjects) in [
        (
            StoreKind::Primary,
            PRIMARY_COMPLETIONS_STREAM,
            primary_completion_subjects(&tenant),
        ),
        (
            StoreKind::Recovery,
            SENDER_RECOVERY_STREAM,
            sender_recovery_subjects(&tenant),
        ),
    ] {
        let printed = json(&stream_args(&tenant, store));

        assert_eq!(printed["name"], name);
        assert_eq!(printed["subjects"], Value::Array(vec![Value::String(subjects)]));
        assert_eq!(printed["storage"], "file");
        assert_eq!(printed["retention"], "limits");
        assert_eq!(printed["discard"], "new");
        assert_eq!(printed["deny_delete"], true);
        assert_eq!(printed["deny_purge"], true);
        assert_eq!(printed["allow_atomic"], true);
        assert_eq!(printed["num_replicas"], JOURNAL_STREAM_REPLICAS as u64);
        require_protected_history(&stream_config(&tenant, store)).unwrap();
    }
}

#[test]
fn monitor_grants_match_invalidation_watch_fixture() {
    let tenant = account();
    for holder in [HolderKind::Sender, HolderKind::Recipient, HolderKind::Recovery] {
        let printed = json(&grants_args(&tenant, holder, RoleKind::Monitor, None));
        assert_eq!(
            printed["publish_allow"],
            Value::Array(vec![
                Value::String(format!("$JS.API.STREAM.INFO.{INVALIDATION_STREAM}")),
                Value::String(format!("$JS.API.STREAM.MSG.GET.{INVALIDATION_STREAM}")),
                Value::String(format!("$JS.API.CONSUMER.CREATE.{INVALIDATION_STREAM}")),
                Value::String(format!("$JS.FC.{INVALIDATION_STREAM}.>")),
            ])
        );
        assert_eq!(
            printed["subscribe_allow"],
            Value::Array(vec![Value::String(format!("{MONITOR_INBOX_PREFIX}.>"))])
        );
        assert_eq!(printed["custom_inbox_prefix"], MONITOR_INBOX_PREFIX);
        assert!(
            printed["publish_allow"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .all(|subject| !subject.contains("PROVIDER_PRIMARY_COMPLETIONS")
                    && !subject.contains("PROVIDER_SENDER_RECOVERIES")
                    && !subject.contains("sealing.v1.lease"))
        );
    }
}

#[test]
fn storage_grants_follow_holder_store_and_inbox() {
    let tenant = account();
    let cases = [
        (
            HolderKind::Sender,
            PRIMARY_COMPLETIONS_STREAM,
            primary_completion_subjects(&tenant),
            SENDER_STORAGE_INBOX_PREFIX,
            SENDER_RECOVERY_STREAM,
        ),
        (
            HolderKind::Recipient,
            PRIMARY_COMPLETIONS_STREAM,
            primary_completion_subjects(&tenant),
            RECIPIENT_STORAGE_INBOX_PREFIX,
            SENDER_RECOVERY_STREAM,
        ),
        (
            HolderKind::Recovery,
            SENDER_RECOVERY_STREAM,
            sender_recovery_subjects(&tenant),
            RECOVERY_STORAGE_INBOX_PREFIX,
            PRIMARY_COMPLETIONS_STREAM,
        ),
    ];
    for (holder, stream, subjects, inbox, sibling) in cases {
        let printed = json(&grants_args(&tenant, holder, RoleKind::Storage, None));
        let publish = printed["publish_allow"].as_array().unwrap();
        assert_eq!(
            publish,
            &vec![
                Value::String(format!("$JS.API.STREAM.INFO.{stream}")),
                Value::String(format!("$JS.API.STREAM.MSG.GET.{stream}")),
                Value::String(subjects),
            ]
        );
        assert_eq!(
            printed["subscribe_allow"],
            Value::Array(vec![Value::String(format!("{inbox}.>"))])
        );
        assert_eq!(printed["custom_inbox_prefix"], inbox);
        assert!(
            publish
                .iter()
                .filter_map(Value::as_str)
                .all(|subject| !subject.contains(sibling) && !subject.contains("sealing.v1.lease"))
        );
    }
    assert_ne!(SENDER_STORAGE_INBOX_PREFIX, RECIPIENT_STORAGE_INBOX_PREFIX);
    assert_ne!(SENDER_STORAGE_INBOX_PREFIX, RECOVERY_STORAGE_INBOX_PREFIX);
}

#[test]
fn lease_grants_use_helpers_and_recovery_stays_on_sender_store() {
    let tenant = account();
    let service = "quinn";
    let runtime = RuntimeService::new(&RuntimeServiceId::new(service).unwrap()).unwrap();
    for (holder, store) in [
        (HolderKind::Sender, JournalLeaseStore::PrimaryCompletions),
        (HolderKind::Recipient, JournalLeaseStore::PrimaryCompletions),
        (HolderKind::Recovery, JournalLeaseStore::SenderRecoveries),
    ] {
        let printed = json(&grants_args(&tenant, holder, RoleKind::Lease, Some(service)));
        let seal = journal_lease_subject(&tenant, &runtime, store, JournalLeaseOperation::Seal);
        let open = journal_lease_subject(&tenant, &runtime, store, JournalLeaseOperation::Open);
        let inbox = journal_lease_inbox_prefix(&tenant, &runtime, store).unwrap();
        assert_eq!(
            printed["publish_allow"],
            Value::Array(vec![Value::String(seal.clone()), Value::String(open.clone())])
        );
        assert_eq!(
            printed["subscribe_allow"],
            Value::Array(vec![Value::String(format!("{}.>", inbox.as_str()))])
        );
        assert_eq!(printed["custom_inbox_prefix"], inbox.as_str());
        assert_eq!(holder.store(), store);
        assert!(seal.contains(store.as_str()));
        assert!(open.contains(store.as_str()));
        assert!(
            printed["publish_allow"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .all(|subject| !subject.contains("$JS.API.STREAM") && !subject.contains("model_access.v1"))
        );
    }
}

#[test]
fn lease_without_service_or_with_invalid_service_is_refused() {
    let tenant = account();
    for role in [RoleKind::Storage, RoleKind::Monitor] {
        assert!(matches!(
            render(&grants_args(&tenant, HolderKind::Sender, role, Some("quinn"))),
            Err(ExportError::UnexpectedService)
        ));
    }
    let missing = render(&grants_args(&tenant, HolderKind::Sender, RoleKind::Lease, None)).unwrap_err();
    assert!(matches!(missing, ExportError::MissingService));
    assert_eq!(missing.to_string(), "lease grants require --service");

    for service in ["", "bad.service", "*", "service/id", "has space"] {
        let error = render(&grants_args(
            &tenant,
            HolderKind::Recovery,
            RoleKind::Lease,
            Some(service),
        ))
        .unwrap_err();
        assert!(matches!(error, ExportError::InvalidService), "{service}");
        assert_eq!(error.to_string(), "invalid runtime service id");
    }
}
