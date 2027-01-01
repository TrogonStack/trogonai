use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nkeys::{KeyPair, XKey};
use trogon_decider_testing::TestCase;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::{RequesterXkey, TenantAccount};

const NOW_SECS: u64 = 1_000_000;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW_SECS)
}

fn tenant_account() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account")
}

fn requester_xkey() -> RequesterXkey {
    RequesterXkey::parse(&XKey::new().public_key()).expect("requester xkey")
}

fn registration() -> AuthoritativeExecutorRegistration {
    AuthoritativeExecutorRegistration {
        tenant_id: NodeId {
            value: "tenant-node".to_owned(),
        },
        tenant_account: tenant_account(),
        principal_id: PrincipalId {
            value: "relay".to_owned(),
        },
        registration_revision: 7,
        recovery_fence: 11,
        reply_xkey: requester_xkey(),
        project_scope: ExecutorProjectScope::Only(vec![ProjectId {
            value: "execution".to_owned(),
        }]),
        issued_at: now() - Duration::from_secs(10),
        expires_at: now() + Duration::from_secs(300),
    }
}

fn issue(expected_revision: u64, registration: AuthoritativeExecutorRegistration) -> IssueExecutorRegistration {
    IssueExecutorRegistration::new(
        "executor-registration/tenant-node/relay".to_owned(),
        expected_revision,
        registration,
    )
    .expect("valid registration")
}

fn withdraw(expected_revision: u64, registration: AuthoritativeExecutorRegistration) -> WithdrawExecutorRegistration {
    WithdrawExecutorRegistration::new(
        "executor-registration/tenant-node/relay".to_owned(),
        expected_revision,
        registration,
    )
    .expect("valid registration")
}

#[test]
fn malformed_registration_cannot_be_issued_or_withdrawn() {
    let mut invalid = registration();
    invalid.expires_at = invalid.issued_at;
    assert_eq!(
        IssueExecutorRegistration::new("registration".to_owned(), 0, invalid.clone()),
        Err(ExecutorRegistrationCommandError::InvalidRegistration)
    );
    assert_eq!(
        WithdrawExecutorRegistration::new("registration".to_owned(), 1, invalid),
        Err(ExecutorRegistrationCommandError::InvalidRegistration)
    );
}

fn issued(registration: &AuthoritativeExecutorRegistration) -> [ExecutorRegistrationEvent; 1] {
    [ExecutorRegistrationEvent::Issued(registration.clone())]
}

#[test]
fn issue_preserves_every_trusted_registration_fact() {
    let registration = registration();
    TestCase::<IssueExecutorRegistration>::default()
        .given_no_history()
        .when(issue(0, registration.clone()))
        .then(issued(&registration))
        .then_state(ExecutorRegistrationState::Live(registration));
}

#[test]
fn issue_rejects_a_conflicting_live_registration_without_an_append() {
    let live = registration();
    let mut conflicting = live.clone();
    conflicting.reply_xkey = requester_xkey();
    conflicting.expires_at += Duration::from_secs(1);
    let command = issue(live.registration_revision, conflicting);

    TestCase::<IssueExecutorRegistration>::default()
        .given(issued(&live))
        .when(command)
        .then_error(ExecutorRegistrationCommandError::ConflictingLiveRegistration);
}

#[test]
fn issue_rejects_a_stale_expected_revision_without_an_append() {
    let live = registration();
    let mut renewal = live.clone();
    renewal.registration_revision += 1;
    let command = issue(live.registration_revision - 1, renewal);

    TestCase::<IssueExecutorRegistration>::default()
        .given(issued(&live))
        .when(command)
        .then_error(ExecutorRegistrationCommandError::StaleExpectedRevision {
            expected: live.registration_revision - 1,
            actual: live.registration_revision,
        });
}

#[test]
fn issue_renews_a_live_registration_only_after_the_expected_revision() {
    let live = registration();
    let mut renewal = live.clone();
    renewal.registration_revision += 1;
    renewal.recovery_fence += 1;
    renewal.reply_xkey = requester_xkey();
    renewal.expires_at += Duration::from_secs(300);
    let command = issue(live.registration_revision, renewal.clone());

    TestCase::<IssueExecutorRegistration>::default()
        .given(issued(&live))
        .when(command)
        .then(issued(&renewal))
        .then_state(ExecutorRegistrationState::Live(renewal));
}

#[test]
fn withdraw_preserves_the_exact_live_registration() {
    let live = registration();
    TestCase::<WithdrawExecutorRegistration>::default()
        .given(issued(&live))
        .when(withdraw(live.registration_revision, live.clone()))
        .then([ExecutorRegistrationEvent::Withdrawn(live.clone())])
        .then_state(ExecutorRegistrationState::Withdrawn(live));
}

#[test]
fn withdraw_rejects_a_stale_expected_revision_without_an_append() {
    let live = registration();
    let command = withdraw(live.registration_revision - 1, live.clone());

    TestCase::<WithdrawExecutorRegistration>::default()
        .given(issued(&live))
        .when(command)
        .then_error(ExecutorRegistrationCommandError::StaleExpectedRevision {
            expected: live.registration_revision - 1,
            actual: live.registration_revision,
        });
}

#[test]
fn withdraw_rejects_different_live_facts_without_an_append() {
    let live = registration();
    let mut changed = live.clone();
    changed.expires_at += Duration::from_secs(1);
    let command = withdraw(live.registration_revision, changed);

    TestCase::<WithdrawExecutorRegistration>::default()
        .given(issued(&live))
        .when(command)
        .then_error(ExecutorRegistrationCommandError::ConflictingLiveRegistration);
}

#[test]
fn a_withdrawn_registration_can_only_be_replaced_by_a_newer_revision() {
    let live = registration();
    let withdrawn = [
        ExecutorRegistrationEvent::Issued(live.clone()),
        ExecutorRegistrationEvent::Withdrawn(live.clone()),
    ];
    let stale = issue(0, live.clone());
    TestCase::<IssueExecutorRegistration>::default()
        .given(withdrawn.clone())
        .when(stale)
        .then_error(ExecutorRegistrationCommandError::StaleExpectedRevision {
            expected: 0,
            actual: live.registration_revision,
        });

    let same_revision = issue(live.registration_revision, live.clone());
    TestCase::<IssueExecutorRegistration>::default()
        .given(withdrawn.clone())
        .when(same_revision)
        .then_error(ExecutorRegistrationCommandError::RevisionNotAdvanced);

    let mut replacement = live.clone();
    replacement.registration_revision += 1;
    replacement.recovery_fence += 1;
    replacement.reply_xkey = requester_xkey();
    let command = issue(live.registration_revision, replacement.clone());
    TestCase::<IssueExecutorRegistration>::default()
        .given(withdrawn)
        .when(command)
        .then(issued(&replacement))
        .then_state(ExecutorRegistrationState::Live(replacement));
}

#[test]
fn replay_rejects_a_withdraw_event_for_different_facts() {
    let live = registration();
    let mut changed = live.clone();
    changed.recovery_fence += 1;

    assert_eq!(
        ExecutorRegistrationState::Live(live)
            .evolve(&ExecutorRegistrationEvent::Withdrawn(changed))
            .err(),
        Some(ExecutorRegistrationEvolveError::ScopeMismatch)
    );
}

#[test]
fn restore_fence_cannot_move_backwards() {
    let live = registration();
    let mut renewal = live.clone();
    renewal.registration_revision += 1;
    renewal.recovery_fence -= 1;
    let command = issue(live.registration_revision, renewal);

    TestCase::<IssueExecutorRegistration>::default()
        .given(issued(&live))
        .when(command)
        .then_error(ExecutorRegistrationCommandError::RestoreFenceRegression);
}
