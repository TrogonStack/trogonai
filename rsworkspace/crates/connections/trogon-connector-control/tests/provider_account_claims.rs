#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::str::FromStr as _;
use std::sync::Arc;

use async_nats::jetstream::{self, kv};
use trogon_connector_control::provider_account_claims::{
    self, ClaimTransition, HoldProviderAccount, HoldProvisionedAccount, ProviderAccountClaimCommandError,
    ProviderAccountClaimState, ProviderAccountClaimStore, ProviderAccountClaimStoreError, ReholdProviderAccount,
    claim_id_for_fingerprint,
};
use trogon_decider::{Decider, Evolve as _};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::account_claims::v1alpha1 as v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn fingerprint() -> types::ProviderAccountFingerprint {
    types::ProviderAccountFingerprint {
        value: vec![7; 32],
        generation: 1,
    }
}

fn claim_id() -> types::ProviderAccountClaimId {
    claim_id_for_fingerprint(&fingerprint()).expect("canonical claim id")
}

fn hold(connection: &str, attempt: &str) -> v1::HoldProviderAccount {
    v1::HoldProviderAccount {
        claim_id: claim_id().into(),
        fingerprint: fingerprint().into(),
        connection_id: types::ConnectionId {
            value: connection.to_owned(),
        }
        .into(),
        attempt_id: types::AuthorizationAttemptId {
            value: attempt.to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    }
}

fn bind(connection: &str) -> ClaimTransition {
    ClaimTransition::try_from(v1::BindProviderAccount {
        claim_id: claim_id().into(),
        connection_id: types::ConnectionId {
            value: connection.to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    })
    .expect("valid command")
}

fn release(connection: &str, reason: v1::ProviderAccountReleaseReason) -> ClaimTransition {
    ClaimTransition::try_from(v1::ReleaseProviderAccount {
        claim_id: claim_id().into(),
        connection_id: types::ConnectionId {
            value: connection.to_owned(),
        }
        .into(),
        reason: reason.into(),
        resource_parent: parent().into(),
    })
    .expect("valid command")
}

fn provisioning() -> types::ProvisioningRef {
    types::ProvisioningRef {
        operation_id: types::CredentialOperationId {
            value: "operation".to_owned(),
        }
        .into(),
        connection: types::ConnectionRef {
            connection_id: types::ConnectionId {
                value: "connection-provisioned".to_owned(),
            }
            .into(),
            resource_parent: parent().into(),
            ..Default::default()
        }
        .into(),
        authorization_generation: 1,
        owner: types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                project_id: parent().project_id,
            }))),
        }
        .into(),
    }
}

fn hold_provisioned() -> HoldProvisionedAccount {
    HoldProvisionedAccount::try_from(v1::HoldProvisionedAccount {
        claim_id: claim_id().into(),
        fingerprint: fingerprint().into(),
        provisioning: provisioning().into(),
    })
    .expect("valid command")
}

fn decide(
    state: ProviderAccountClaimState,
    command: &impl Decider<
        State = ProviderAccountClaimState,
        Event = provider_account_claims::ProviderAccountClaimEvent,
        DecideError = ProviderAccountClaimCommandError,
    >,
) -> Result<ProviderAccountClaimState, ProviderAccountClaimCommandError> {
    trogon_decider_testing::evaluate_decision(state, command)
        .map(|result| result.0)
        .map_err(|error| match error {
            trogon_decider::DecisionError::Rejected(error) => error,
            other => panic!("unexpected decision error: {other}"),
        })
}

#[test]
fn claim_id_uses_the_documented_canonical_fingerprint_format() {
    let fingerprint = types::ProviderAccountFingerprint {
        value: hex::decode("db8df16fb583f98ca4aa0be689de8dc1aa3f9f3001911c58e158ca67cc074ec4")
            .expect("fixture fingerprint"),
        generation: 7,
    };
    assert_eq!(
        claim_id_for_fingerprint(&fingerprint).expect("claim id").value,
        "g7_243xb7WD-Yykqgvmid6Nwao_nzABkRxY4VjKZ8wHTsQ"
    );
    assert!(
        claim_id_for_fingerprint(&types::ProviderAccountFingerprint {
            value: vec![0; 31],
            generation: 1,
        })
        .is_none()
    );
    assert!(
        claim_id_for_fingerprint(&types::ProviderAccountFingerprint {
            value: vec![0; 32],
            generation: 0,
        })
        .is_none()
    );
}

#[test]
fn hold_bind_release_and_rehold_preserve_claim_identity() {
    let state = decide(
        ProviderAccountClaimState::default(),
        &HoldProviderAccount::try_from(hold("connection-a", "attempt-a")).expect("valid command"),
    )
    .expect("hold");
    let claim = state.present().expect("present");
    let original = std::ptr::from_ref(claim);
    assert_eq!(claim.claim_id.as_option(), Some(&claim_id()));
    assert_eq!(claim.fingerprint.as_option(), Some(&fingerprint()));
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held)
    );
    assert_eq!(
        claim.holder.as_option(),
        Some(&types::ConnectionId {
            value: "connection-a".to_owned()
        })
    );
    assert_eq!(
        claim.holding_attempt_id.as_option(),
        Some(&types::AuthorizationAttemptId {
            value: "attempt-a".to_owned()
        })
    );

    let state = decide(state, &bind("connection-a")).expect("bind");
    let claim = state.present().expect("present");
    assert_eq!(std::ptr::from_ref(claim), original);
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Bound)
    );
    assert!(claim.holding_attempt_id.is_unset());
    assert!(claim.provisioning.is_unset());

    let state = decide(
        state,
        &release("connection-a", v1::ProviderAccountReleaseReason::HolderRevoked),
    )
    .expect("release");
    let claim = state.present().expect("present");
    assert_eq!(std::ptr::from_ref(claim), original);
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Released)
    );
    assert!(claim.holder.is_unset());
    assert!(claim.holding_attempt_id.is_unset());
    assert_eq!(claim.claim_id.as_option(), Some(&claim_id()));
    assert_eq!(claim.fingerprint.as_option(), Some(&fingerprint()));

    let rehold = ReholdProviderAccount::try_from(hold("connection-b", "attempt-b")).expect("valid command");
    let state = decide(state, &rehold).expect("rehold");
    let claim = state.present().expect("present");
    assert_eq!(std::ptr::from_ref(claim), original);
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held)
    );
    assert_eq!(
        claim.holder.as_option(),
        Some(&types::ConnectionId {
            value: "connection-b".to_owned()
        })
    );
    assert_eq!(claim.claim_id.as_option(), Some(&claim_id()));
    assert_eq!(claim.fingerprint.as_option(), Some(&fingerprint()));
}

#[test]
fn genesis_hold_requires_the_claim_id_derived_from_the_fingerprint() {
    let mut command = hold("connection-a", "attempt-a");
    command.claim_id = types::ProviderAccountClaimId {
        value: "g1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
    }
    .into();
    assert!(matches!(
        HoldProviderAccount::try_from(command),
        Err(ProviderAccountClaimCommandError::FingerprintMismatch)
    ));
}

#[test]
fn bind_and_release_require_the_holder() {
    let state = decide(
        ProviderAccountClaimState::default(),
        &HoldProviderAccount::try_from(hold("connection-a", "attempt-a")).expect("valid command"),
    )
    .expect("hold");
    assert!(matches!(
        decide(state.clone(), &bind("connection-b")),
        Err(ProviderAccountClaimCommandError::HolderMismatch)
    ));
    assert!(matches!(
        decide(
            state,
            &release("connection-b", v1::ProviderAccountReleaseReason::HolderAborted)
        ),
        Err(ProviderAccountClaimCommandError::HolderMismatch)
    ));
}

#[test]
fn rehold_requires_a_released_claim_and_the_same_fingerprint() {
    let state = decide(
        ProviderAccountClaimState::default(),
        &HoldProviderAccount::try_from(hold("connection-a", "attempt-a")).expect("valid command"),
    )
    .expect("hold");
    assert!(matches!(
        decide(
            state.clone(),
            &ReholdProviderAccount::try_from(hold("connection-b", "attempt-b")).expect("valid command")
        ),
        Err(ProviderAccountClaimCommandError::AlreadyHeld)
    ));
    let state = decide(
        state,
        &release("connection-a", v1::ProviderAccountReleaseReason::HolderAborted),
    )
    .expect("release");
    let mut other_fingerprint = hold("connection-b", "attempt-b");
    other_fingerprint.fingerprint = types::ProviderAccountFingerprint {
        value: vec![9; 32],
        generation: 1,
    }
    .into();
    assert!(matches!(
        decide(
            state,
            &ReholdProviderAccount::try_from(other_fingerprint).expect("valid command")
        ),
        Err(ProviderAccountClaimCommandError::FingerprintMismatch)
    ));
}

#[test]
fn provisioned_hold_uses_the_provisioning_connection_as_holder() {
    let state = decide(ProviderAccountClaimState::default(), &hold_provisioned()).expect("provisioned hold");
    let claim = state.present().expect("present");
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held)
    );
    assert_eq!(
        claim.holder.as_option(),
        Some(&types::ConnectionId {
            value: "connection-provisioned".to_owned()
        })
    );
    assert_eq!(claim.resource_parent.as_option(), Some(&parent()));
    assert!(claim.holding_attempt_id.is_unset());
    assert_eq!(claim.provisioning.as_option(), Some(&provisioning()));
}

#[test]
fn release_requires_a_known_reason() {
    let command = v1::ReleaseProviderAccount {
        claim_id: claim_id().into(),
        connection_id: types::ConnectionId {
            value: "connection-a".to_owned(),
        }
        .into(),
        reason: v1::ProviderAccountReleaseReason::Unspecified.into(),
        resource_parent: parent().into(),
    };
    assert!(matches!(
        ClaimTransition::try_from(command),
        Err(ProviderAccountClaimCommandError::Invalid(_))
    ));
}

#[test]
fn replay_rejects_a_parent_change() {
    let held = provider_account_claims::ProviderAccountClaimEvent::from(v1::ProviderAccountHeld {
        claim_id: claim_id().into(),
        fingerprint: fingerprint().into(),
        connection_id: types::ConnectionId {
            value: "connection-a".to_owned(),
        }
        .into(),
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt-a".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    });
    let state = ProviderAccountClaimState::default()
        .evolve(&held)
        .expect("genesis replay");
    let foreign = types::ProjectResourceParent {
        project_id: ProjectId {
            value: "another-project".to_owned(),
        }
        .into(),
    };
    let bound = provider_account_claims::ProviderAccountClaimEvent::from(v1::ProviderAccountBound {
        claim_id: claim_id().into(),
        connection_id: types::ConnectionId {
            value: "connection-a".to_owned(),
        }
        .into(),
        resource_parent: foreign.into(),
    });
    assert!(matches!(
        state.evolve(&bound),
        Err(provider_account_claims::ProviderAccountClaimEvolveError::IdentityMismatch)
    ));
}

async fn test_store(
    server: &JetStreamTestServer,
    prefix: &str,
    parent: &types::ProjectResourceParent,
) -> ProviderAccountClaimStore {
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CLAIM_EVENTS".to_owned(),
            subjects: vec![format!("{prefix}.>")],
            storage: jetstream::stream::StorageType::File,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CLAIM_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    ProviderAccountClaimStore::new(js, events, snapshots, prefix, parent).expect("protected store")
}

fn command_id(sequence: u128) -> CommandId {
    CommandId::from_str(&format!("00000000-0000-4000-8000-{sequence:012}")).expect("command id")
}

#[tokio::test]
async fn jetstream_store_recovers_commands_and_preserves_identity() {
    let server = JetStreamTestServer::start().await;
    let store = test_store(&server, "connections.account_claims.events.v1alpha1", &parent()).await;

    let hold_command = HoldProviderAccount::try_from(hold("connection-a", "attempt-a")).expect("valid command");
    let revision = store.hold(command_id(1), &hold_command).await.expect("hold");
    assert_eq!(
        store.hold(command_id(1), &hold_command).await.expect("idempotent hold"),
        revision
    );
    assert_eq!(
        store
            .recover(claim_id().value.as_str(), command_id(1))
            .await
            .expect("recover"),
        Some(revision)
    );
    let (state, loaded_revision) = store.load(claim_id().value.as_str()).await.expect("load");
    assert_eq!(loaded_revision, Some(revision));
    assert_eq!(state.lifecycle(), Some(v1::ProviderAccountClaimLifecycle::Held));
    assert_eq!(
        state.present().expect("present").claim_id.as_option(),
        Some(&claim_id())
    );

    let different = hold("connection-b", "attempt-b");
    assert!(matches!(
        store
            .hold(
                command_id(1),
                &HoldProviderAccount::try_from(different).expect("valid command")
            )
            .await,
        Err(ProviderAccountClaimStoreError::Conflict)
    ));

    let bound = store
        .transition(command_id(2), &bind("connection-a"), revision)
        .await
        .expect("bind");
    assert_eq!(
        store
            .transition(command_id(2), &bind("connection-a"), revision)
            .await
            .expect("idempotent bind"),
        bound
    );
    let released = store
        .transition(
            command_id(3),
            &release("connection-a", v1::ProviderAccountReleaseReason::HolderRevoked),
            bound,
        )
        .await
        .expect("release");
    assert!(matches!(
        store.transition(command_id(2), &bind("connection-a"), bound).await,
        Err(ProviderAccountClaimStoreError::Conflict)
    ));

    let reheld = store
        .rehold(
            command_id(4),
            &ReholdProviderAccount::try_from(hold("connection-b", "attempt-b")).expect("valid command"),
            released,
        )
        .await
        .expect("rehold");
    let (state, loaded_revision) = store.load(claim_id().value.as_str()).await.expect("load");
    assert_eq!(loaded_revision, Some(reheld));
    let claim = state.present().expect("present");
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held)
    );
    assert_eq!(
        claim.holder.as_option(),
        Some(&types::ConnectionId {
            value: "connection-b".to_owned()
        })
    );
    assert_eq!(claim.claim_id.as_option(), Some(&claim_id()));
    assert_eq!(claim.fingerprint.as_option(), Some(&fingerprint()));
}

#[tokio::test]
async fn jetstream_store_scopes_claims_to_the_exact_custody_project() {
    let server = JetStreamTestServer::start().await;
    let prefix = "connections.account_claims.events.v1alpha1";
    let project_a = types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project-a".to_owned(),
        }
        .into(),
    };
    let project_b = types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project-b".to_owned(),
        }
        .into(),
    };
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CLAIM_EVENTS".to_owned(),
            subjects: vec![format!("{prefix}.>")],
            storage: jetstream::stream::StorageType::File,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CLAIM_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let store_a = ProviderAccountClaimStore::new(js.clone(), events.clone(), snapshots.clone(), prefix, &project_a)
        .expect("store a");
    let store_b = ProviderAccountClaimStore::new(js, events, snapshots, prefix, &project_b).expect("store b");

    let mut command_a = hold("connection-a", "attempt-a");
    command_a.resource_parent = project_a.clone().into();
    let mut command_b = hold("connection-b", "attempt-b");
    command_b.resource_parent = project_b.clone().into();
    store_a
        .hold(
            command_id(1),
            &HoldProviderAccount::try_from(command_a.clone()).expect("valid command"),
        )
        .await
        .expect("hold a");
    store_b
        .hold(
            command_id(1),
            &HoldProviderAccount::try_from(command_b).expect("valid command"),
        )
        .await
        .expect("hold b");

    let (state_a, _) = store_a.load(claim_id().value.as_str()).await.expect("load a");
    let (state_b, _) = store_b.load(claim_id().value.as_str()).await.expect("load b");
    assert_eq!(
        state_a.present().expect("present").resource_parent.as_option(),
        Some(&project_a)
    );
    assert_eq!(
        state_b.present().expect("present").resource_parent.as_option(),
        Some(&project_b)
    );

    let mut foreign = command_a;
    foreign.resource_parent = project_b.into();
    assert!(matches!(
        store_a
            .hold(
                command_id(2),
                &HoldProviderAccount::try_from(foreign).expect("valid command")
            )
            .await,
        Err(ProviderAccountClaimStoreError::IdentityMismatch)
    ));
}

#[tokio::test]
async fn command_identity_is_scoped_to_the_claim_stream() {
    let server = JetStreamTestServer::start().await;
    let store = test_store(&server, "connections.account_claims.events.v1alpha1", &parent()).await;
    let first = hold("connection-a", "attempt-a");
    let mut second = hold("connection-b", "attempt-b");
    second.fingerprint = types::ProviderAccountFingerprint {
        value: vec![9; 32],
        generation: 1,
    }
    .into();
    second.claim_id = claim_id_for_fingerprint(second.fingerprint.as_option().expect("fingerprint"))
        .expect("derived")
        .into();

    store
        .hold(
            command_id(1),
            &HoldProviderAccount::try_from(first).expect("valid command"),
        )
        .await
        .expect("first claim");
    store
        .hold(
            command_id(1),
            &HoldProviderAccount::try_from(second.clone()).expect("valid command"),
        )
        .await
        .expect("second claim");

    let (first_state, _) = store.load(claim_id().value.as_str()).await.expect("first load");
    let (second_state, _) = store
        .load(second.claim_id.as_option().expect("claim id").value.as_str())
        .await
        .expect("second load");
    assert_eq!(
        first_state.present().expect("present").holder.as_option(),
        Some(&types::ConnectionId {
            value: "connection-a".to_owned()
        })
    );
    assert_eq!(
        second_state.present().expect("present").holder.as_option(),
        Some(&types::ConnectionId {
            value: "connection-b".to_owned()
        })
    );
}

#[tokio::test]
async fn jetstream_store_holds_provisioned_accounts() {
    let server = JetStreamTestServer::start().await;
    let store = test_store(&server, "connections.account_claims.events.v1alpha1", &parent()).await;
    let command = hold_provisioned();
    let revision = store
        .hold_provisioned(command_id(1), &command)
        .await
        .expect("hold provisioned");
    let (state, loaded_revision) = store.load(claim_id().value.as_str()).await.expect("load");
    assert_eq!(loaded_revision, Some(revision));
    let claim = state.present().expect("present");
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held)
    );
    assert_eq!(
        claim.holder.as_option(),
        Some(&types::ConnectionId {
            value: "connection-provisioned".to_owned()
        })
    );
    assert_eq!(claim.resource_parent.as_option(), Some(&parent()));
    assert!(claim.holding_attempt_id.is_unset());
    assert_eq!(claim.provisioning.as_option(), Some(&provisioning()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_two_holder_race_has_exactly_one_winner() {
    let server = JetStreamTestServer::start().await;
    let store = test_store(&server, "connections.account_claims.events.v1alpha1", &parent()).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for (connection, attempt, sequence) in [("connection-a", "attempt-a", 1), ("connection-b", "attempt-b", 2)] {
        let store = store.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            let command = HoldProviderAccount::try_from(hold(connection, attempt)).expect("valid command");
            barrier.wait().await;
            store.hold(command_id(sequence), &command).await
        }));
    }
    let first = handles.remove(0).await.expect("first join");
    let second = handles.remove(0).await.expect("second join");
    let results = [&first, &second];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    for error in results.iter().filter_map(|result| result.as_ref().err()) {
        assert!(
            matches!(error, ProviderAccountClaimStoreError::AlreadyHeld),
            "unexpected error: {error:?}"
        );
    }

    let (state, revision) = store.load(claim_id().value.as_str()).await.expect("load");
    assert_eq!(revision, Some(1), "exactly one genesis event may exist");
    let claim = state.present().expect("present");
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held)
    );
    let winner = claim.holder.as_option().expect("holder").value.as_str();
    assert!(winner == "connection-a" || winner == "connection-b");
    assert_eq!(claim.claim_id.as_option(), Some(&claim_id()));
    assert_eq!(claim.fingerprint.as_option(), Some(&fingerprint()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_rehold_after_release_has_exactly_one_winner() {
    let server = JetStreamTestServer::start().await;
    let store = test_store(&server, "connections.account_claims.events.v1alpha1", &parent()).await;
    let held = store
        .hold(
            command_id(1),
            &HoldProviderAccount::try_from(hold("connection-a", "attempt-a")).expect("valid command"),
        )
        .await
        .expect("hold");
    let bound = store
        .transition(command_id(2), &bind("connection-a"), held)
        .await
        .expect("bind");
    let released = store
        .transition(
            command_id(3),
            &release("connection-a", v1::ProviderAccountReleaseReason::HolderRevoked),
            bound,
        )
        .await
        .expect("release");

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for (connection, attempt, sequence) in [("connection-b", "attempt-b", 4), ("connection-c", "attempt-c", 5)] {
        let store = store.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            let command = ReholdProviderAccount::try_from(hold(connection, attempt)).expect("valid command");
            barrier.wait().await;
            store.rehold(command_id(sequence), &command, released).await
        }));
    }
    let first = handles.remove(0).await.expect("first join");
    let second = handles.remove(0).await.expect("second join");
    let results = [&first, &second];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    for error in results.iter().filter_map(|result| result.as_ref().err()) {
        assert!(
            matches!(error, ProviderAccountClaimStoreError::AlreadyHeld),
            "unexpected error: {error:?}"
        );
    }

    let (state, revision) = store.load(claim_id().value.as_str()).await.expect("load");
    assert_eq!(revision, Some(released + 1));
    let claim = state.present().expect("present");
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held)
    );
    let winner = claim.holder.as_option().expect("holder").value.as_str();
    assert!(winner == "connection-b" || winner == "connection-c");
    assert_eq!(claim.claim_id.as_option(), Some(&claim_id()));
    assert_eq!(claim.fingerprint.as_option(), Some(&fingerprint()));
}

#[tokio::test]
async fn unprotected_history_is_refused() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "UNPROTECTED_CLAIMS".to_owned(),
            subjects: vec!["claims.>".to_owned()],
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "UNPROTECTED_CLAIM_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    assert!(matches!(
        ProviderAccountClaimStore::new(js, events, snapshots, "claims", &parent()),
        Err(ProviderAccountClaimStoreError::Unprotected(_))
    ));
}
