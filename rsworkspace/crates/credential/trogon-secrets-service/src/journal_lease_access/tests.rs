use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use nkeys::KeyPair;
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};
use trogon_key_custody::journal_generation::JournalStore;

use super::{
    JournalLeaseAccessError, JournalLeaseGrants, JournalLeaseNotGranted, JournalLeaseOperation, JournalLeaseScope,
    JournalLeaseScopeError,
};
use crate::TenantAccount;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn service(id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_principal(PrincipalKind::Service, &PrincipalId::new(id).unwrap())
}

fn scope(tenant: &TenantAccount, id: &str, store: JournalStore, operation: JournalLeaseOperation) -> JournalLeaseScope {
    JournalLeaseScope::from_fields(tenant.clone(), service(id), store, operation).unwrap()
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

#[test]
fn parse_and_fields_roundtrip_primary_completions_seal() {
    let tenant = tenant();
    let expected = scope(
        &tenant,
        "journal-writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    let subject = expected.subject();
    assert_eq!(
        subject,
        format!(
            "{}.sealing.v1.lease.service.journal-writer.{}.seal",
            tenant.as_str(),
            JournalStore::PrimaryCompletions.as_str()
        )
    );
    let parsed = JournalLeaseScope::parse(&subject).unwrap();
    assert_eq!(parsed, expected);
    assert_eq!(
        parsed.series().to_string(),
        format!("{}.{}", tenant.as_str(), JournalStore::PrimaryCompletions.as_str())
    );
    assert_eq!(parsed.store(), JournalStore::PrimaryCompletions);
    assert_eq!(parsed.operation(), JournalLeaseOperation::Seal);
    assert_eq!(parsed.principal().kind(), PrincipalKind::Service);
}

#[test]
fn parse_and_fields_roundtrip_sender_recoveries_open() {
    let tenant = tenant();
    let expected = scope(
        &tenant,
        "journal-reader",
        JournalStore::SenderRecoveries,
        JournalLeaseOperation::Open,
    );
    assert_eq!(JournalLeaseScope::parse(&expected.subject()).unwrap(), expected);
    assert_eq!(expected.store(), JournalStore::SenderRecoveries);
    assert_eq!(expected.operation(), JournalLeaseOperation::Open);
}

#[test]
fn from_fields_rejects_a_non_service_principal() {
    let tenant = tenant();
    let agent = SubjectPrincipal::from_principal(PrincipalKind::Agent, &PrincipalId::new("writer").unwrap());
    assert_eq!(
        JournalLeaseScope::from_fields(
            tenant,
            agent,
            JournalStore::PrimaryCompletions,
            JournalLeaseOperation::Seal
        ),
        Err(JournalLeaseScopeError::NotAService)
    );
}

#[test]
fn parse_rejects_wildcards_session_files_sibling_suffix_and_operation() {
    let tenant = tenant();
    let tenant = tenant.as_str();
    let primary = JournalStore::PrimaryCompletions.as_str();
    let sender = JournalStore::SenderRecoveries.as_str();
    for subject in [
        format!("{tenant}.sealing.v1.lease.service.*.{primary}.seal"),
        format!("{tenant}.sealing.v1.lease.service.writer.{primary}.>"),
        format!("{tenant}.sealing.v1.lease.service.writer.SESSION_EVENTS.seal"),
        format!("{tenant}.sealing.v1.lease.service.writer.OBJ_files.seal"),
        format!("{tenant}.sealing.v1.lease.agent.writer.{primary}.seal"),
        format!("{tenant}.sealing.v1.lease.person.writer.{primary}.seal"),
        format!("{tenant}.sealing.v1.lease.service.writer.{primary}.seal.extra"),
        format!("{tenant}.sealing.v1.lease.service.writer.{primary}.close"),
        format!("{tenant}.secrets.v1.lease.service.writer.{primary}.seal"),
        format!("sealing.v1.lease.service.writer.{primary}.seal"),
        format!("{tenant}.sealing.v1.lease.service.writer.{primary}_ARCHIVE.seal"),
        format!("{tenant}.sealing.v1.lease.service.writer.{sender}S.seal"),
    ] {
        assert!(JournalLeaseScope::parse(&subject).is_err(), "accepted {subject}");
    }
}

#[test]
fn parse_rejects_a_tenant_that_fails_account_checksum_validation() {
    let valid = KeyPair::new_account().public_key();
    let mut broken = valid.clone().into_bytes();
    let last = broken.len() - 1;
    broken[last] = if broken[last] == b'A' { b'B' } else { b'A' };
    let broken = String::from_utf8(broken).unwrap();
    let primary = JournalStore::PrimaryCompletions.as_str();
    assert!(TenantAccount::parse(&valid).is_ok());
    assert!(TenantAccount::parse(&broken).is_err());
    assert!(matches!(
        JournalLeaseScope::parse(&format!("{broken}.sealing.v1.lease.service.writer.{primary}.seal")),
        Err(JournalLeaseScopeError::Tenant(_))
    ));
    assert_eq!(
        JournalLeaseScope::parse(&format!("fake-tenant.sealing.v1.lease.service.writer.{primary}.seal")),
        Err(JournalLeaseScopeError::Tenant(crate::TenantAccountError::NotAPublicKey))
    );
    assert_eq!(
        JournalLeaseScope::parse(&format!(
            "{}.sealing.v1.lease.service.writer.{primary}.seal",
            KeyPair::new_user().public_key()
        )),
        Err(JournalLeaseScopeError::Tenant(crate::TenantAccountError::NotAnAccount))
    );
}

#[test]
fn grants_admit_only_the_exact_installed_scope_and_operation() {
    let tenant = tenant();
    let grants = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::PrimaryCompletions,
        NonZeroUsize::new(2).unwrap(),
        0,
    );
    let seal = scope(
        &tenant,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    let open = scope(
        &tenant,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Open,
    );
    let other = scope(
        &tenant,
        "other",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    grants.install(seal.clone()).unwrap();

    let live = grants.retain(&seal, deadline()).unwrap();
    live.require_live().unwrap();
    assert_eq!(live.scope(), &seal);
    assert_eq!(live.issuer_invalidation_revision(), 0);

    assert_eq!(
        grants.retain(&open, deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );
    assert_eq!(
        grants.retain(&other, deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );
    assert_eq!(
        grants.authorize_subject(&open.subject(), deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );
}

#[test]
fn grants_refuse_sibling_journal_store_even_when_principal_and_operation_match() {
    let tenant = tenant();
    let primary = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::PrimaryCompletions,
        NonZeroUsize::new(2).unwrap(),
        0,
    );
    let sender_seal = scope(
        &tenant,
        "writer",
        JournalStore::SenderRecoveries,
        JournalLeaseOperation::Seal,
    );
    assert_eq!(
        primary.install(sender_seal.clone()).err(),
        Some(JournalLeaseAccessError::Tenant)
    );
    assert_eq!(
        primary.retain(&sender_seal, deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );
    assert_eq!(
        primary.authorize_subject(&sender_seal.subject(), deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );

    let sender = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::SenderRecoveries,
        NonZeroUsize::new(1).unwrap(),
        0,
    );
    let primary_open = scope(
        &tenant,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Open,
    );
    assert_eq!(
        sender.install(primary_open).err(),
        Some(JournalLeaseAccessError::Tenant)
    );
}

#[test]
fn independent_store_grants_do_not_share_admission() {
    let tenant = tenant();
    let primary = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::PrimaryCompletions,
        NonZeroUsize::new(1).unwrap(),
        0,
    );
    let sender = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::SenderRecoveries,
        NonZeroUsize::new(1).unwrap(),
        0,
    );
    let primary_seal = scope(
        &tenant,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    let sender_seal = scope(
        &tenant,
        "writer",
        JournalStore::SenderRecoveries,
        JournalLeaseOperation::Seal,
    );
    primary.install(primary_seal.clone()).unwrap();
    sender.install(sender_seal.clone()).unwrap();

    primary
        .retain(&primary_seal, deadline())
        .unwrap()
        .require_live()
        .unwrap();
    sender.retain(&sender_seal, deadline()).unwrap().require_live().unwrap();
    assert_eq!(
        primary.retain(&sender_seal, deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );
    assert_eq!(
        sender.retain(&primary_seal, deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );
}

#[test]
fn authorize_subject_rejects_malformed_and_session_subjects() {
    let grants = JournalLeaseGrants::new(
        tenant(),
        JournalStore::PrimaryCompletions,
        NonZeroUsize::new(1).unwrap(),
        0,
    );
    assert_eq!(
        grants.authorize_subject("not-a-lease-subject", deadline()).err(),
        Some(JournalLeaseNotGranted::Subject)
    );
    let tenant = tenant();
    assert_eq!(
        grants
            .authorize_subject(
                &format!(
                    "{}.sealing.v1.lease.service.writer.SESSION_EVENTS.seal",
                    tenant.as_str()
                ),
                deadline()
            )
            .err(),
        Some(JournalLeaseNotGranted::Subject)
    );
}

#[test]
fn withdrawing_one_scope_leaves_an_independent_sibling_live() {
    let tenant = tenant();
    let grants = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::SenderRecoveries,
        NonZeroUsize::new(2).unwrap(),
        0,
    );
    let seal = scope(
        &tenant,
        "writer",
        JournalStore::SenderRecoveries,
        JournalLeaseOperation::Seal,
    );
    let open = scope(
        &tenant,
        "reader",
        JournalStore::SenderRecoveries,
        JournalLeaseOperation::Open,
    );
    let seal_handle = grants.install(seal.clone()).unwrap();
    grants.install(open.clone()).unwrap();

    let seal_lease = grants.retain(&seal, deadline()).unwrap();
    let open_lease = grants.retain(&open, deadline()).unwrap();
    grants.withdraw(seal_handle).unwrap();

    assert_eq!(seal_lease.require_live(), Err(JournalLeaseNotGranted::Withdrawn));
    assert_eq!(
        grants.retain(&seal, deadline()).err(),
        Some(JournalLeaseNotGranted::Missing)
    );
    open_lease.require_live().unwrap();
    grants.retain(&open, deadline()).unwrap();
}

#[test]
fn replacing_a_scope_does_not_revive_the_previous_handle_or_lease() {
    let tenant = tenant();
    let grants = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::PrimaryCompletions,
        NonZeroUsize::new(1).unwrap(),
        0,
    );
    let seal = scope(
        &tenant,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    let first = grants.install(seal.clone()).unwrap();
    let first_lease = grants.retain(&seal, deadline()).unwrap();

    let second = grants.install(seal.clone()).unwrap();
    assert_eq!(first.scope(), second.scope());
    assert_eq!(grants.withdraw(first), Err(JournalLeaseAccessError::StaleHandle));
    assert_eq!(first_lease.require_live(), Err(JournalLeaseNotGranted::Withdrawn));

    let second_lease = grants.retain(&seal, deadline()).unwrap();
    second_lease.require_live().unwrap();
    grants.withdraw(second).unwrap();
    assert_eq!(second_lease.require_live(), Err(JournalLeaseNotGranted::Withdrawn));
}

#[test]
fn capacity_bounds_distinct_scopes_but_allows_replacing_one() {
    let tenant = tenant();
    let grants = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::PrimaryCompletions,
        NonZeroUsize::new(1).unwrap(),
        0,
    );
    let first = scope(
        &tenant,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    let second = scope(
        &tenant,
        "reader",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Open,
    );
    grants.install(first.clone()).unwrap();
    assert_eq!(grants.install(second).err(), Some(JournalLeaseAccessError::Capacity));
    grants.install(first).unwrap();
}

#[test]
fn deadline_and_invalidation_fence_in_flight_issuance() {
    let tenant = tenant();
    let grants = JournalLeaseGrants::new(
        tenant.clone(),
        JournalStore::PrimaryCompletions,
        NonZeroUsize::new(1).unwrap(),
        0,
    );
    let seal = scope(
        &tenant,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    grants.install(seal.clone()).unwrap();
    grants.apply_invalidation(40);

    let live = grants.retain(&seal, deadline()).unwrap();
    assert_eq!(live.issuer_invalidation_revision(), 40);
    live.require_live().unwrap();

    grants.apply_invalidation(41);
    assert_eq!(live.require_live(), Err(JournalLeaseNotGranted::InvalidationRevision));

    assert_eq!(
        grants.retain(&seal, Instant::now() - Duration::from_secs(1)).err(),
        Some(JournalLeaseNotGranted::Deadline)
    );
}

#[tokio::test]
async fn old_handles_cannot_withdraw_reinstalled_or_independently_issued_grants() {
    let account = tenant();
    let seal = scope(
        &account,
        "writer",
        JournalStore::PrimaryCompletions,
        JournalLeaseOperation::Seal,
    );
    let grants = JournalLeaseGrants::new(account.clone(), JournalStore::PrimaryCompletions, NonZeroUsize::MIN, 42);
    let independent = JournalLeaseGrants::new(account, JournalStore::PrimaryCompletions, NonZeroUsize::MIN, 42);
    assert_eq!(
        grants
            .install(scope(
                &tenant(),
                "writer",
                JournalStore::PrimaryCompletions,
                JournalLeaseOperation::Seal
            ))
            .unwrap_err(),
        JournalLeaseAccessError::Tenant
    );
    let stale = grants.install(seal.clone()).unwrap();
    let replaced = grants.install(seal.clone()).unwrap();
    grants.withdraw(replaced).unwrap();
    grants.install(seal.clone()).unwrap();
    let foreign = independent.install(seal.clone()).unwrap();
    assert_eq!(grants.withdraw(stale), Err(JournalLeaseAccessError::StaleHandle));
    assert_eq!(grants.withdraw(foreign), Err(JournalLeaseAccessError::StaleHandle));
    let lease = grants.retain(&seal, deadline()).unwrap();
    grants.apply_invalidation(41);
    assert_eq!(lease.issuer_invalidation_revision(), 42);
    lease.require_live().unwrap();
    grants.withdraw_all();
    tokio::time::timeout(Duration::from_secs(1), lease.withdrawn())
        .await
        .unwrap();
    assert_eq!(lease.require_live(), Err(JournalLeaseNotGranted::Withdrawn));
}

#[tokio::test]
async fn backend_loss_fences_existing_leases_and_new_calls() {
    for close in [false, true] {
        let tenant = tenant();
        let scope = scope(
            &tenant,
            "journal-writer",
            JournalStore::SenderRecoveries,
            JournalLeaseOperation::Seal,
        );
        let (owner, ready) = tokio::sync::watch::channel(());
        let grants =
            JournalLeaseGrants::new(tenant, JournalStore::SenderRecoveries, NonZeroUsize::MIN, 1).with_backend(ready);
        grants.install(scope.clone()).unwrap();
        let lease = grants.retain(&scope, deadline()).unwrap();
        lease.require_live().unwrap();
        if close {
            drop(owner);
        } else {
            owner.send_replace(());
        }
        tokio::time::timeout(Duration::from_secs(1), lease.withdrawn())
            .await
            .unwrap();
        assert_eq!(lease.require_live(), Err(JournalLeaseNotGranted::Withdrawn));
        assert!(matches!(
            grants.retain(&scope, deadline()),
            Err(JournalLeaseNotGranted::Withdrawn)
        ));
        assert!(matches!(
            grants.install(scope),
            Err(JournalLeaseAccessError::BackendWithdrawn)
        ));
    }
}
