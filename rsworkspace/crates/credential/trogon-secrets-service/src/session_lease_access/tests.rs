use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use nkeys::KeyPair;
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};

use super::{
    SESSION_EVENTS_STORE, SessionLeaseAccessError, SessionLeaseGrants, SessionLeaseNotGranted, SessionLeaseOperation,
    SessionLeaseScope, SessionLeaseScopeError,
};
use crate::TenantAccount;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn service(id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_principal(PrincipalKind::Service, &PrincipalId::new(id).unwrap())
}

fn scope(tenant: &TenantAccount, id: &str, operation: SessionLeaseOperation) -> SessionLeaseScope {
    SessionLeaseScope::from_fields(tenant.clone(), service(id), operation).unwrap()
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

#[test]
fn parse_and_fields_roundtrip_the_exact_subject_and_series() {
    let tenant = tenant();
    let expected = scope(&tenant, "session-writer", SessionLeaseOperation::Seal);
    let subject = expected.subject();
    assert_eq!(
        subject,
        format!(
            "{}.sealing.v1.lease.service.session-writer.{}.seal",
            tenant.as_str(),
            SESSION_EVENTS_STORE
        )
    );
    let parsed = SessionLeaseScope::parse(&subject).unwrap();
    assert_eq!(parsed, expected);
    assert_eq!(
        parsed.series().to_string(),
        format!("{}.{}", tenant.as_str(), SESSION_EVENTS_STORE)
    );
    assert_eq!(parsed.operation(), SessionLeaseOperation::Seal);
    assert_eq!(parsed.principal().kind(), PrincipalKind::Service);
}

#[test]
fn open_operation_roundtrips() {
    let tenant = tenant();
    let expected = scope(&tenant, "session-reader", SessionLeaseOperation::Open);
    assert_eq!(SessionLeaseScope::parse(&expected.subject()).unwrap(), expected);
}

#[test]
fn from_fields_rejects_a_non_service_principal() {
    let tenant = tenant();
    let agent = SubjectPrincipal::from_principal(PrincipalKind::Agent, &PrincipalId::new("writer").unwrap());
    assert_eq!(
        SessionLeaseScope::from_fields(tenant, agent, SessionLeaseOperation::Seal),
        Err(SessionLeaseScopeError::NotAService)
    );
}

#[test]
fn parse_rejects_wildcards_wrong_store_kind_suffix_and_operation() {
    let tenant = tenant();
    let tenant = tenant.as_str();
    let good = format!("{tenant}.sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.seal");
    for subject in [
        format!("{tenant}.sealing.v1.lease.service.*.{SESSION_EVENTS_STORE}.seal"),
        format!("{tenant}.sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.>"),
        format!("{tenant}.sealing.v1.lease.service.writer.OBJ_files.seal"),
        format!("{tenant}.sealing.v1.lease.agent.writer.{SESSION_EVENTS_STORE}.seal"),
        format!("{tenant}.sealing.v1.lease.person.writer.{SESSION_EVENTS_STORE}.seal"),
        format!("{tenant}.sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.seal.extra"),
        format!("{tenant}.sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.close"),
        format!("{tenant}.secrets.v1.lease.service.writer.{SESSION_EVENTS_STORE}.seal"),
        format!("sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.seal"),
        good.replace(SESSION_EVENTS_STORE, "SESSION_EVENTS_ARCHIVE"),
    ] {
        assert!(SessionLeaseScope::parse(&subject).is_err(), "accepted {subject}");
    }
}

#[test]
fn parse_rejects_a_tenant_that_fails_account_checksum_validation() {
    let valid = KeyPair::new_account().public_key();
    let mut broken = valid.clone().into_bytes();
    let last = broken.len() - 1;
    broken[last] = if broken[last] == b'A' { b'B' } else { b'A' };
    let broken = String::from_utf8(broken).unwrap();
    assert!(TenantAccount::parse(&valid).is_ok());
    assert!(TenantAccount::parse(&broken).is_err());
    assert!(matches!(
        SessionLeaseScope::parse(&format!(
            "{broken}.sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.seal"
        )),
        Err(SessionLeaseScopeError::Tenant(_))
    ));
    assert_eq!(
        SessionLeaseScope::parse(&format!(
            "fake-tenant.sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.seal"
        )),
        Err(SessionLeaseScopeError::Tenant(crate::TenantAccountError::NotAPublicKey))
    );
    assert_eq!(
        SessionLeaseScope::parse(&format!(
            "{}.sealing.v1.lease.service.writer.{SESSION_EVENTS_STORE}.seal",
            KeyPair::new_user().public_key()
        )),
        Err(SessionLeaseScopeError::Tenant(crate::TenantAccountError::NotAnAccount))
    );
}

#[test]
fn grants_admit_only_the_exact_installed_scope() {
    let tenant = tenant();
    let grants = SessionLeaseGrants::new(tenant.clone(), NonZeroUsize::new(2).unwrap(), 0);
    let seal = scope(&tenant, "writer", SessionLeaseOperation::Seal);
    let open = scope(&tenant, "writer", SessionLeaseOperation::Open);
    let other = scope(&tenant, "other", SessionLeaseOperation::Seal);
    grants.install(seal.clone()).unwrap();

    let live = grants.retain(&seal, deadline()).unwrap();
    live.require_live().unwrap();
    assert_eq!(live.scope(), &seal);
    assert_eq!(live.issuer_invalidation_revision(), 0);

    assert_eq!(
        grants.retain(&open, deadline()).err(),
        Some(SessionLeaseNotGranted::Missing)
    );
    assert_eq!(
        grants.retain(&other, deadline()).err(),
        Some(SessionLeaseNotGranted::Missing)
    );
    assert_eq!(
        grants.authorize_subject(&open.subject(), deadline()).err(),
        Some(SessionLeaseNotGranted::Missing)
    );
}

#[test]
fn authorize_subject_rejects_malformed_subjects_without_reading_payload_authority() {
    let grants = SessionLeaseGrants::new(tenant(), NonZeroUsize::new(1).unwrap(), 0);
    assert_eq!(
        grants.authorize_subject("not-a-lease-subject", deadline()).err(),
        Some(SessionLeaseNotGranted::Subject)
    );
}

#[test]
fn withdrawing_one_scope_leaves_an_independent_sibling_live() {
    let tenant = tenant();
    let grants = SessionLeaseGrants::new(tenant.clone(), NonZeroUsize::new(2).unwrap(), 0);
    let seal = scope(&tenant, "writer", SessionLeaseOperation::Seal);
    let open = scope(&tenant, "reader", SessionLeaseOperation::Open);
    let seal_handle = grants.install(seal.clone()).unwrap();
    grants.install(open.clone()).unwrap();

    let seal_lease = grants.retain(&seal, deadline()).unwrap();
    let open_lease = grants.retain(&open, deadline()).unwrap();
    grants.withdraw(seal_handle).unwrap();

    assert_eq!(seal_lease.require_live(), Err(SessionLeaseNotGranted::Withdrawn));
    assert_eq!(
        grants.retain(&seal, deadline()).err(),
        Some(SessionLeaseNotGranted::Missing)
    );
    open_lease.require_live().unwrap();
    grants.retain(&open, deadline()).unwrap();
}

#[test]
fn replacing_a_scope_does_not_revive_the_previous_handle_or_lease() {
    let tenant = tenant();
    let grants = SessionLeaseGrants::new(tenant.clone(), NonZeroUsize::new(1).unwrap(), 0);
    let seal = scope(&tenant, "writer", SessionLeaseOperation::Seal);
    let first = grants.install(seal.clone()).unwrap();
    let first_lease = grants.retain(&seal, deadline()).unwrap();

    let second = grants.install(seal.clone()).unwrap();
    assert_eq!(first.scope(), second.scope());
    assert_eq!(grants.withdraw(first), Err(SessionLeaseAccessError::StaleHandle));
    assert_eq!(first_lease.require_live(), Err(SessionLeaseNotGranted::Withdrawn));

    let second_lease = grants.retain(&seal, deadline()).unwrap();
    second_lease.require_live().unwrap();
    grants.withdraw(second).unwrap();
    assert_eq!(second_lease.require_live(), Err(SessionLeaseNotGranted::Withdrawn));
}

#[test]
fn capacity_bounds_distinct_scopes_but_allows_replacing_one() {
    let tenant = tenant();
    let grants = SessionLeaseGrants::new(tenant.clone(), NonZeroUsize::new(1).unwrap(), 0);
    let first = scope(&tenant, "writer", SessionLeaseOperation::Seal);
    let second = scope(&tenant, "reader", SessionLeaseOperation::Open);
    grants.install(first.clone()).unwrap();
    assert_eq!(grants.install(second).err(), Some(SessionLeaseAccessError::Capacity));
    grants.install(first).unwrap();
}

#[test]
fn deadline_and_invalidation_fence_in_flight_issuance() {
    let tenant = tenant();
    let grants = SessionLeaseGrants::new(tenant.clone(), NonZeroUsize::new(1).unwrap(), 0);
    let seal = scope(&tenant, "writer", SessionLeaseOperation::Seal);
    grants.install(seal.clone()).unwrap();
    grants.apply_invalidation(40);

    let live = grants.retain(&seal, deadline()).unwrap();
    assert_eq!(live.issuer_invalidation_revision(), 40);
    live.require_live().unwrap();

    grants.apply_invalidation(41);
    assert_eq!(live.require_live(), Err(SessionLeaseNotGranted::InvalidationRevision));

    assert_eq!(
        grants.retain(&seal, Instant::now() - Duration::from_secs(1)).err(),
        Some(SessionLeaseNotGranted::Deadline)
    );
}

#[tokio::test]
async fn old_handles_cannot_withdraw_reinstalled_or_independently_issued_grants() {
    let account = tenant();
    let seal = scope(&account, "writer", SessionLeaseOperation::Seal);
    let grants = SessionLeaseGrants::new(account.clone(), NonZeroUsize::MIN, 42);
    let independent = SessionLeaseGrants::new(account, NonZeroUsize::MIN, 42);
    assert_eq!(
        grants
            .install(scope(&tenant(), "writer", SessionLeaseOperation::Seal))
            .unwrap_err(),
        SessionLeaseAccessError::Tenant
    );
    let stale = grants.install(seal.clone()).unwrap();
    let replaced = grants.install(seal.clone()).unwrap();
    grants.withdraw(replaced).unwrap();
    grants.install(seal.clone()).unwrap();
    let foreign = independent.install(seal.clone()).unwrap();
    assert_eq!(grants.withdraw(stale), Err(SessionLeaseAccessError::StaleHandle));
    assert_eq!(grants.withdraw(foreign), Err(SessionLeaseAccessError::StaleHandle));
    let lease = grants.retain(&seal, deadline()).unwrap();
    grants.apply_invalidation(41);
    assert_eq!(lease.issuer_invalidation_revision(), 42);
    lease.require_live().unwrap();
    grants.withdraw_all();
    tokio::time::timeout(Duration::from_secs(1), lease.withdrawn())
        .await
        .unwrap();
    assert_eq!(lease.require_live(), Err(SessionLeaseNotGranted::Withdrawn));
}
