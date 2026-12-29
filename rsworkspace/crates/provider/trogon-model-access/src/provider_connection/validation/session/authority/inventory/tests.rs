use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use buffa::Message as _;
use ed25519_dalek::SigningKey;
use nkeys::KeyPair;
use rand_core::OsRng;
use sha2::{Digest as _, Sha256};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_session_plan::{ManagedTurnPinParts, ManagedTurnPins, wire::agent};
use trogon_session_store::{SessionAdmissionLease, wire};

use super::*;

const FAR_FUTURE_MS: u64 = 4_102_444_800_000;
const LIVE_TIMEOUT: Duration = Duration::from_secs(5);

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn driver() -> ModelDriverRef {
    ModelDriverRef {
        driver_id: Some("responses".into()),
        version: Some("1".into()),
        definition_digest: digest(b"responses").into(),
        translation_contract: agent::ConfigurationContractRef {
            message_type: "fixture.Translation".into(),
            version: "1".into(),
            definition_digest: digest(b"fixture.Translation").into(),
        }
        .into(),
    }
}

fn launch_for(account: &TenantAccount) -> ReadyLaunch {
    ReadyLaunch {
        tenant: account.clone(),
        key: SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap(),
        attempt: "attempt".into(),
        execution_subject: "supervisor".into(),
        start_digest: [1; 32],
        host_artifact_digest: [2; 32],
        supervisor_artifact_digest: [3; 32],
        product_artifact_digest: [4; 32],
        adapter_artifact_digest: [5; 32],
        supervisor_key: SigningKey::generate(&mut OsRng).verifying_key(),
        confirmation_key: SigningKey::generate(&mut OsRng).verifying_key(),
    }
}

fn primary_for(account: &TenantAccount, launch: &ReadyLaunch) -> PrimaryAccessPins {
    PrimaryAccessPins {
        tenant: account.clone(),
        key: launch.key.clone(),
        attempt: launch.attempt.clone(),
        reader: SubjectPrincipal::from_tokens("person", "fixture").unwrap(),
        audience: NatsToken::new("model-access").unwrap(),
        plan_digest: [6; 32],
        model: "gpt-4.1".into(),
        driver: driver(),
    }
}

pub(super) fn start_bytes(session_id: &str, attempt: &str) -> Vec<u8> {
    let mut command = wire::StartExecutionAttempt {
        session_id: session_id.into(),
        execution_attempt_id: attempt.into(),
        attempt_number: 1,
        session_execution_plan_digest: wire::Digest {
            algorithm: "sha256".into(),
            value: vec![6; 32],
        }
        .into(),
        host_artifact_ref: wire::ClaimCheck {
            storage_ref: wire::StorageLocator { value: "host".into() }.into(),
            digest: wire::Digest {
                algorithm: "sha256".into(),
                value: vec![2; 32],
            }
            .into(),
        }
        .into(),
        authenticated_remote_subject: Some("supervisor".into()),
        ..Default::default()
    };
    command.started_at.get_or_insert_default().seconds = 1;
    command.encode_to_vec()
}

pub(super) fn end_bytes(session_id: &str, attempt: &str) -> Vec<u8> {
    let mut command = wire::EndExecutionAttempt {
        session_id: session_id.into(),
        execution_attempt_id: attempt.into(),
        outcome: wire::AttemptOutcome::ATTEMPT_OUTCOME_TERMINATED.into(),
        ..Default::default()
    };
    command.ended_at.get_or_insert_default().seconds = 2;
    command.encode_to_vec()
}

fn start_for(account: &TenantAccount, launch: &ReadyLaunch) -> StartCommandPins {
    StartCommandPins {
        tenant: account.clone(),
        key: launch.key.clone(),
        attempt: launch.attempt.clone(),
        caller: SubjectPrincipal::from_tokens("person", "scheduler").unwrap(),
        original: start_bytes(launch.key.session_id(), &launch.attempt),
    }
}

fn end_for(account: &TenantAccount, launch: &ReadyLaunch) -> EndCommandPins {
    EndCommandPins {
        tenant: account.clone(),
        key: launch.key.clone(),
        attempt: launch.attempt.clone(),
        caller: SubjectPrincipal::from_tokens("person", "exit").unwrap(),
        original: end_bytes(launch.key.session_id(), &launch.attempt),
    }
}

fn recovered_for(account: &TenantAccount, launch: &ReadyLaunch) -> RecoveredExitPins {
    RecoveredExitPins {
        end: end_for(account, launch),
        start_digest: launch.start_digest,
    }
}

fn turn_for(account: &TenantAccount, launch: &ReadyLaunch) -> TurnAccessPins {
    TurnAccessPins {
        tenant: account.clone(),
        pins: ManagedTurnPins::new(ManagedTurnPinParts {
            caller: SubjectPrincipal::from_tokens("person", "reader").unwrap(),
            outcome_writer: SubjectPrincipal::from_tokens("service", "writer").unwrap(),
            key: launch.key.clone(),
            plan_digest: [8; 32],
            execution_attempt_id: launch.attempt.clone(),
            started_digest: launch.start_digest,
            turn_id: "turn-one".into(),
            user_message_id: "user-one".into(),
            assistant_message_id: "assistant-one".into(),
            prompt_text_digest: [10; 32],
        })
        .unwrap(),
    }
}

fn turn_parts(pins: &ManagedTurnPins) -> ManagedTurnPinParts {
    ManagedTurnPinParts {
        caller: pins.caller().clone(),
        outcome_writer: pins.outcome_writer().clone(),
        key: pins.key().clone(),
        plan_digest: *pins.plan_digest(),
        execution_attempt_id: pins.execution_attempt_id().into(),
        started_digest: *pins.started_digest(),
        turn_id: pins.turn_id().into(),
        user_message_id: pins.user_message_id().into(),
        assistant_message_id: pins.assistant_message_id().into(),
        prompt_text_digest: *pins.prompt_text_digest(),
    }
}

async fn open_approvals(account: &TenantAccount) -> (JetStreamTestServer, AttemptApprovals) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_stream(approval_stream_config(account)).await.unwrap();
    let approvals = AttemptApprovals::open(&js, account.clone()).await.unwrap();
    (server, approvals)
}

async fn wait_withdrawn(mut live: tokio::sync::watch::Receiver<bool>) {
    if !*live.borrow() || live.has_changed().unwrap_or(true) {
        return;
    }
    tokio::time::timeout(LIVE_TIMEOUT, live.changed())
        .await
        .expect("live withdrawal must arrive within the bounded timeout")
        .expect("approval live channel must stay open until withdrawal");
    assert!(!*live.borrow() || live.has_changed().unwrap_or(true));
}

#[tokio::test]
async fn missing_approval_cannot_be_watched() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let primary = primary_for(&account, &launch);
    assert!(matches!(
        approvals.watch_launch(launch.clone()).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_primary(primary).await,
        Err(GrantError::Denied)
    ));
}

#[tokio::test]
async fn mismatched_pins_are_denied_independently() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let primary = primary_for(&account, &launch);
    let start = start_for(&account, &launch);
    let end = end_for(&account, &launch);
    // A malformed first request must not consume either one-use subject.
    let mut wrong_start = start.clone();
    let mut wrong_end = end.clone();
    std::mem::swap(&mut wrong_start.original, &mut wrong_end.original);
    assert!(matches!(
        approvals.approve_start(&wrong_start, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.approve_end(&wrong_end, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    let launch_revision = approvals.approve_launch(&launch, FAR_FUTURE_MS).await.unwrap();
    let primary_revision = approvals.approve_primary(&primary, FAR_FUTURE_MS).await.unwrap();
    let start_revision = approvals.approve_start(&start, FAR_FUTURE_MS).await.unwrap();
    let end_revision = approvals.approve_end(&end, FAR_FUTURE_MS).await.unwrap();
    assert!(launch_revision > 0);
    assert!(primary_revision > 0);
    assert!(start_revision > 0);
    assert!(end_revision > 0);

    let mut wrong_launch = launch.clone();
    wrong_launch.attempt = "other-attempt".into();
    assert!(matches!(
        approvals.watch_launch(wrong_launch.clone()).await,
        Err(GrantError::Denied)
    ));
    wrong_launch.start_digest[0] ^= 1;
    wrong_launch.attempt = launch.attempt.clone();
    assert!(matches!(
        approvals.watch_launch(wrong_launch).await,
        Err(GrantError::Denied)
    ));

    let mut wrong_primary = primary.clone();
    wrong_primary.plan_digest[0] ^= 1;
    assert!(matches!(
        approvals.watch_primary(wrong_primary.clone()).await,
        Err(GrantError::Denied)
    ));
    wrong_primary.plan_digest = primary.plan_digest;
    wrong_primary.model = "other-model".into();
    assert!(matches!(
        approvals.watch_primary(wrong_primary).await,
        Err(GrantError::Denied)
    ));

    let mut mismatched_start = start.clone();
    mismatched_start.original = start_bytes(mismatched_start.key.session_id(), "other-attempt");
    assert!(matches!(
        approvals.approve_start(&mismatched_start, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    let mut substituted = start.clone();
    let mut command = wire::StartExecutionAttempt::decode_from_slice(&substituted.original).unwrap();
    command.attempt_number += 1;
    substituted.original = command.encode_to_vec();
    assert!(matches!(
        approvals.watch_start(substituted).await,
        Err(GrantError::Denied)
    ));

    let mut mismatched_end = end.clone();
    mismatched_end.original = end_bytes(mismatched_end.key.session_id(), "other-attempt");
    assert!(matches!(
        approvals.approve_end(&mismatched_end, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    let mut substituted_end = end.clone();
    let mut command = wire::EndExecutionAttempt::decode_from_slice(&substituted_end.original).unwrap();
    command.detail = Some("changed".into());
    substituted_end.original = command.encode_to_vec();
    assert!(matches!(
        approvals.watch_end(substituted_end).await,
        Err(GrantError::Denied)
    ));

    approvals.watch_launch(launch).await.unwrap();
    approvals.watch_primary(primary).await.unwrap();
    approvals.watch_start(start).await.unwrap();
    approvals.watch_end(end).await.unwrap();
}

#[tokio::test]
async fn shared_approval_stream_denies_open_and_stops_existing_watch() {
    let owner = tenant();
    let (server, approvals) = open_approvals(&owner).await;
    let js = server.jetstream().await;
    let launch = launch_for(&owner);
    approvals.approve_launch(&launch, FAR_FUTURE_MS).await.unwrap();
    let watched = approvals.watch_launch(launch).await.unwrap();
    assert!(*watched.live.borrow());

    let mut shared = approval_stream_config(&owner);
    shared.subjects.push(approval_subjects(&tenant()));
    js.update_stream(shared).await.unwrap();
    assert!(matches!(
        AttemptApprovals::open(&js, owner).await,
        Err(GrantError::Unavailable)
    ));
    wait_withdrawn(watched.live.clone()).await;
}

#[tokio::test]
async fn wrong_tenant_cannot_open_or_reuse_another_accounts_history() {
    let owner = tenant();
    let foreign = tenant();
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_stream(approval_stream_config(&owner)).await.unwrap();
    assert!(matches!(
        AttemptApprovals::open(&js, foreign.clone()).await,
        Err(GrantError::Unavailable)
    ));
    let approvals = AttemptApprovals::open(&js, owner.clone()).await.unwrap();
    let foreign_launch = launch_for(&foreign);
    let foreign_primary = primary_for(&foreign, &foreign_launch);
    assert!(matches!(
        approvals.approve_launch(&foreign_launch, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.approve_primary(&foreign_primary, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_launch(foreign_launch).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_primary(foreign_primary).await,
        Err(GrantError::Denied)
    ));
}

#[tokio::test]
async fn expired_approvals_fail_closed() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let primary = primary_for(&account, &launch);
    let past = now_ms() - 1;
    assert!(matches!(
        approvals.approve_launch(&launch, past).await,
        Err(GrantError::Expired)
    ));
    assert!(matches!(
        approvals.approve_primary(&primary, past).await,
        Err(GrantError::Expired)
    ));
    let soon = now_ms() + 2000;
    approvals.approve_launch(&launch, soon).await.unwrap();
    approvals.approve_primary(&primary, soon).await.unwrap();
    let execution = approvals.watch_launch(launch.clone()).await.unwrap();
    let model = approvals.watch_primary(primary.clone()).await.unwrap();
    tokio::join!(wait_withdrawn(execution.live), wait_withdrawn(model.live));
    assert!(Instant::now() >= execution.deadline && Instant::now() >= model.deadline);
    assert!(matches!(approvals.watch_launch(launch).await, Err(GrantError::Expired)));
    assert!(matches!(
        approvals.watch_primary(primary).await,
        Err(GrantError::Expired)
    ));
}

#[tokio::test]
async fn launch_and_primary_use_separate_live_signals() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let primary = primary_for(&account, &launch);
    let launch_revision = approvals.approve_launch(&launch, FAR_FUTURE_MS).await.unwrap();
    let primary_revision = approvals.approve_primary(&primary, FAR_FUTURE_MS).await.unwrap();
    let watched_launch = approvals.watch_launch(launch.clone()).await.unwrap();
    let watched_primary = approvals.watch_primary(primary.clone()).await.unwrap();
    assert!(!watched_launch.live.same_channel(&watched_primary.live));
    assert!(*watched_launch.live.borrow());
    assert!(*watched_primary.live.borrow());

    approvals.revoke_launch(&launch, launch_revision).await.unwrap();
    wait_withdrawn(watched_launch.live.clone()).await;
    assert!(*watched_primary.live.borrow());
    assert!(!watched_primary.live.has_changed().unwrap_or(true));

    approvals.revoke_primary(&primary, primary_revision).await.unwrap();
    wait_withdrawn(watched_primary.live.clone()).await;
}

#[tokio::test]
async fn start_and_end_commands_use_separate_live_signals_and_revocation() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let start = start_for(&account, &launch);
    let end = end_for(&account, &launch);
    let start_revision = approvals.approve_start(&start, FAR_FUTURE_MS).await.unwrap();
    let end_revision = approvals.approve_end(&end, FAR_FUTURE_MS).await.unwrap();
    let watched_start = approvals.watch_start(start.clone()).await.unwrap();
    let watched_end = approvals.watch_end(end.clone()).await.unwrap();
    assert_eq!(watched_start.pins.original, start.original);
    assert_eq!(watched_end.pins.original, end.original);
    assert_eq!(watched_start.pins.caller, start.caller);
    assert_eq!(watched_end.pins.caller, end.caller);
    assert!(!watched_start.live.same_channel(&watched_end.live));
    assert!(*watched_start.live.borrow());
    assert!(*watched_end.live.borrow());

    approvals.revoke_start(&start, start_revision).await.unwrap();
    wait_withdrawn(watched_start.live.clone()).await;
    assert!(*watched_end.live.borrow());
    assert!(!watched_end.live.has_changed().unwrap_or(true));
    assert!(matches!(
        approvals.approve_start(&start, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_start(start.clone()).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));

    approvals.revoke_end(&end, end_revision).await.unwrap();
    wait_withdrawn(watched_end.live.clone()).await;
    assert!(matches!(
        approvals.watch_end(end).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
}

#[tokio::test]
async fn stale_revoke_is_rejected_without_withdrawing_a_live_grant() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let primary = primary_for(&account, &launch);
    let launch_revision = approvals.approve_launch(&launch, FAR_FUTURE_MS).await.unwrap();
    let primary_revision = approvals.approve_primary(&primary, FAR_FUTURE_MS).await.unwrap();
    let watched_launch = approvals.watch_launch(launch.clone()).await.unwrap();
    let watched_primary = approvals.watch_primary(primary.clone()).await.unwrap();

    assert!(matches!(
        approvals.revoke_launch(&launch, 0).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.revoke_primary(&primary, 0).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.revoke_launch(&launch, launch_revision + 1).await,
        Err(GrantError::Denied | GrantError::Revoked)
    ));
    assert!(matches!(
        approvals.revoke_primary(&primary, primary_revision + 1).await,
        Err(GrantError::Denied | GrantError::Revoked)
    ));
    assert!(*watched_launch.live.borrow());
    assert!(*watched_primary.live.borrow());
    assert!(!watched_launch.live.has_changed().unwrap_or(true));
    assert!(!watched_primary.live.has_changed().unwrap_or(true));

    approvals.revoke_launch(&launch, launch_revision).await.unwrap();
    approvals.revoke_primary(&primary, primary_revision).await.unwrap();
    wait_withdrawn(watched_launch.live.clone()).await;
    wait_withdrawn(watched_primary.live.clone()).await;
}

#[tokio::test]
async fn withdrawal_is_irreversible_and_never_restores_an_old_grant() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let primary = primary_for(&account, &launch);
    let launch_revision = approvals.approve_launch(&launch, FAR_FUTURE_MS).await.unwrap();
    let primary_revision = approvals.approve_primary(&primary, FAR_FUTURE_MS).await.unwrap();
    let watched_launch = approvals.watch_launch(launch.clone()).await.unwrap();
    let watched_primary = approvals.watch_primary(primary.clone()).await.unwrap();

    approvals.revoke_launch(&launch, launch_revision).await.unwrap();
    approvals.revoke_primary(&primary, primary_revision).await.unwrap();
    wait_withdrawn(watched_launch.live.clone()).await;
    wait_withdrawn(watched_primary.live.clone()).await;

    assert!(matches!(
        approvals.approve_launch(&launch, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.approve_primary(&primary, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_launch(launch.clone()).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_primary(primary.clone()).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.revoke_launch(&launch, launch_revision).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.revoke_primary(&primary, primary_revision).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
    assert!(!*watched_launch.live.borrow() || watched_launch.live.has_changed().unwrap_or(true));
    assert!(!*watched_primary.live.borrow() || watched_primary.live.has_changed().unwrap_or(true));
}

#[tokio::test]
async fn stream_loss_or_replacement_fails_closed_with_a_bounded_live_timeout() {
    let account = tenant();
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_stream(approval_stream_config(&account)).await.unwrap();
    let approvals = AttemptApprovals::open(&js, account.clone()).await.unwrap();
    let launch = launch_for(&account);
    let primary = primary_for(&account, &launch);
    let launch_revision = approvals.approve_launch(&launch, FAR_FUTURE_MS).await.unwrap();
    let primary_revision = approvals.approve_primary(&primary, FAR_FUTURE_MS).await.unwrap();
    let watched_launch = approvals.watch_launch(launch.clone()).await.unwrap();
    let watched_primary = approvals.watch_primary(primary.clone()).await.unwrap();
    assert!(*watched_launch.live.borrow());
    assert!(*watched_primary.live.borrow());

    js.delete_stream(APPROVAL_STREAM).await.unwrap();
    let replacement = js.create_stream(approval_stream_config(&account)).await.unwrap();
    assert!(matches!(
        approvals.revoke_launch(&launch, launch_revision).await,
        Err(GrantError::Unavailable | GrantError::Denied | GrantError::Revoked)
    ));
    assert!(matches!(
        approvals.revoke_primary(&primary, primary_revision).await,
        Err(GrantError::Unavailable | GrantError::Denied | GrantError::Revoked)
    ));
    wait_withdrawn(watched_launch.live.clone()).await;
    wait_withdrawn(watched_primary.live.clone()).await;
    assert_eq!(replacement.get_info().await.unwrap().state.messages, 0);

    let reopened = AttemptApprovals::open(&js, account.clone()).await.unwrap();
    assert!(matches!(
        reopened.watch_launch(launch.clone()).await,
        Err(GrantError::Denied | GrantError::Unavailable | GrantError::Revoked)
    ));
    assert!(matches!(
        reopened.watch_primary(primary.clone()).await,
        Err(GrantError::Denied | GrantError::Unavailable | GrantError::Revoked)
    ));
    assert!(!*watched_launch.live.borrow() || watched_launch.live.has_changed().unwrap_or(true));
    assert!(!*watched_primary.live.borrow() || watched_primary.live.has_changed().unwrap_or(true));
}

#[tokio::test]
async fn recovered_exit_denies_tampering_replay_and_unavailable_pins() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let recovered = recovered_for(&account, &launch);

    assert!(matches!(
        approvals.watch_recovered_exit(recovered.clone()).await,
        Err(GrantError::Denied)
    ));

    let mut unavailable = recovered.clone();
    unavailable.end.original = start_bytes(launch.key.session_id(), &launch.attempt);
    // Wrong-phase bytes never become a recovered-exit grant.
    assert!(matches!(
        approvals.approve_recovered_exit(&unavailable, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    unavailable.end.original.clear();
    assert!(matches!(
        approvals.approve_recovered_exit(&unavailable, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));

    let revision = approvals
        .approve_recovered_exit(&recovered, FAR_FUTURE_MS)
        .await
        .unwrap();
    assert!(revision > 0);
    // Exact retry recovers the same revision; a different expiry cannot rewrite it.
    assert_eq!(
        approvals
            .approve_recovered_exit(&recovered, FAR_FUTURE_MS)
            .await
            .unwrap(),
        revision
    );
    assert!(matches!(
        approvals.approve_recovered_exit(&recovered, FAR_FUTURE_MS + 1).await,
        Err(GrantError::Replay)
    ));

    let mut tampered_end = recovered.clone();
    let mut command = wire::EndExecutionAttempt::decode_from_slice(&tampered_end.end.original).unwrap();
    command.detail = Some("changed".into());
    tampered_end.end.original = command.encode_to_vec();
    assert!(matches!(
        approvals.watch_recovered_exit(tampered_end).await,
        Err(GrantError::Denied)
    ));

    let mut tampered_start = recovered.clone();
    tampered_start.start_digest[0] ^= 1;
    assert!(matches!(
        approvals.watch_recovered_exit(tampered_start).await,
        Err(GrantError::Denied)
    ));

    let watched = approvals.watch_recovered_exit(recovered.clone()).await.unwrap();
    assert_eq!(watched.pins.end.original, recovered.end.original);
    assert_eq!(watched.pins.start_digest, recovered.start_digest);
    assert!(*watched.live.borrow());
    assert!(watched.deadline > Instant::now());
}

#[tokio::test]
async fn recovered_exit_and_ordinary_end_exclude_each_other_on_one_subject() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let end = end_for(&account, &launch);
    let recovered = recovered_for(&account, &launch);

    let end_revision = approvals.approve_end(&end, FAR_FUTURE_MS).await.unwrap();
    assert!(matches!(
        approvals.approve_recovered_exit(&recovered, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_recovered_exit(recovered.clone()).await,
        Err(GrantError::Denied)
    ));
    approvals.watch_end(end.clone()).await.unwrap();
    approvals.revoke_end(&end, end_revision).await.unwrap();
    assert!(matches!(
        approvals.approve_recovered_exit(&recovered, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Revoked | GrantError::Denied)
    ));

    let other = tenant();
    let (_other_server, other_approvals) = open_approvals(&other).await;
    let other_launch = launch_for(&other);
    let other_end = end_for(&other, &other_launch);
    let other_recovered = recovered_for(&other, &other_launch);
    let recovered_revision = other_approvals
        .approve_recovered_exit(&other_recovered, FAR_FUTURE_MS)
        .await
        .unwrap();
    assert!(matches!(
        other_approvals.approve_end(&other_end, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Denied)
    ));
    assert!(matches!(
        other_approvals.watch_end(other_end.clone()).await,
        Err(GrantError::Denied)
    ));
    other_approvals
        .watch_recovered_exit(other_recovered.clone())
        .await
        .unwrap();
    other_approvals
        .revoke_recovered_exit(&other_recovered, recovered_revision)
        .await
        .unwrap();
    assert!(matches!(
        other_approvals.approve_end(&other_end, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Revoked | GrantError::Denied)
    ));
}

#[tokio::test]
async fn recovered_exit_revocation_withdraws_live_and_blocks_reuse() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let recovered = recovered_for(&account, &launch);
    let revision = approvals
        .approve_recovered_exit(&recovered, FAR_FUTURE_MS)
        .await
        .unwrap();
    let watched = approvals.watch_recovered_exit(recovered.clone()).await.unwrap();
    assert!(*watched.live.borrow());

    assert!(matches!(
        approvals.revoke_recovered_exit(&recovered, 0).await,
        Err(GrantError::Denied)
    ));
    assert!(*watched.live.borrow());
    assert!(!watched.live.has_changed().unwrap_or(true));

    approvals.revoke_recovered_exit(&recovered, revision).await.unwrap();
    wait_withdrawn(watched.live.clone()).await;
    assert!(matches!(
        approvals.watch_recovered_exit(recovered.clone()).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.approve_recovered_exit(&recovered, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.revoke_recovered_exit(&recovered, revision).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
}

#[tokio::test]
async fn recovered_exit_stream_loss_fails_closed_as_unavailable() {
    let account = tenant();
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_stream(approval_stream_config(&account)).await.unwrap();
    let approvals = AttemptApprovals::open(&js, account.clone()).await.unwrap();
    let launch = launch_for(&account);
    let recovered = recovered_for(&account, &launch);
    let revision = approvals
        .approve_recovered_exit(&recovered, FAR_FUTURE_MS)
        .await
        .unwrap();
    let watched = approvals.watch_recovered_exit(recovered.clone()).await.unwrap();
    assert!(*watched.live.borrow());

    js.delete_stream(APPROVAL_STREAM).await.unwrap();
    assert!(matches!(
        approvals.revoke_recovered_exit(&recovered, revision).await,
        Err(GrantError::Unavailable | GrantError::Denied | GrantError::Revoked)
    ));
    wait_withdrawn(watched.live.clone()).await;
    js.create_stream(approval_stream_config(&account)).await.unwrap();
    let reopened = AttemptApprovals::open(&js, account).await.unwrap();
    assert!(matches!(
        reopened.watch_recovered_exit(recovered).await,
        Err(GrantError::Denied | GrantError::Unavailable | GrantError::Revoked)
    ));
}

#[tokio::test]
async fn turn_approval_covers_expiry_withdrawal_cross_tenant_pin_changes_and_replay() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let turn = turn_for(&account, &launch);

    assert!(matches!(
        approvals.watch_turn(turn.clone()).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.approve_turn(&turn, now_ms() - 1).await,
        Err(GrantError::Expired)
    ));

    let foreign = tenant();
    let foreign_turn = turn_for(&foreign, &launch_for(&foreign));
    assert!(matches!(
        approvals.approve_turn(&foreign_turn, FAR_FUTURE_MS).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        approvals.watch_turn(foreign_turn).await,
        Err(GrantError::Denied)
    ));

    let revision = approvals.approve_turn(&turn, FAR_FUTURE_MS).await.unwrap();
    assert_eq!(approvals.approve_turn(&turn, FAR_FUTURE_MS).await.unwrap(), revision);
    assert!(matches!(
        approvals.approve_turn(&turn, FAR_FUTURE_MS + 1).await,
        Err(GrantError::Replay)
    ));

    let mut other_writer = turn_parts(&turn.pins);
    other_writer.outcome_writer = SubjectPrincipal::from_tokens("service", "intruder").unwrap();
    assert!(matches!(
        approvals
            .watch_turn(TurnAccessPins {
                tenant: account.clone(),
                pins: ManagedTurnPins::new(other_writer).unwrap(),
            })
            .await,
        Err(GrantError::Denied)
    ));

    let mut changed_prompt = turn_parts(&turn.pins);
    changed_prompt.prompt_text_digest[0] ^= 1;
    assert!(matches!(
        approvals
            .watch_turn(TurnAccessPins {
                tenant: account.clone(),
                pins: ManagedTurnPins::new(changed_prompt).unwrap(),
            })
            .await,
        Err(GrantError::Denied)
    ));

    // A source grant that reuses the turn id stays on a different role subject.
    let source_shaped = SourceAccessPins {
        tenant: account.clone(),
        key: turn.pins.key().clone(),
        grant_id: NatsToken::new(turn.pins.turn_id()).unwrap(),
        caller: turn.pins.caller().clone(),
        plan_digest: *turn.pins.plan_digest(),
    };
    approvals.approve_source(&source_shaped, FAR_FUTURE_MS).await.unwrap();
    let watched = approvals.watch_turn(turn.clone()).await.unwrap();
    let lease = watched.into_authorized(&account, &turn.pins).unwrap();
    lease.require_live().unwrap();

    approvals.revoke_turn(&turn, revision).await.unwrap();
    tokio::time::timeout(LIVE_TIMEOUT, lease.withdrawn())
        .await
        .expect("revoked turn lease must withdraw within the bounded timeout");
    assert!(lease.require_live().is_err());
    assert!(matches!(
        approvals.watch_turn(turn.clone()).await,
        Err(GrantError::Revoked | GrantError::Denied)
    ));
    assert!(matches!(
        approvals.approve_turn(&turn, FAR_FUTURE_MS).await,
        Err(GrantError::Replay | GrantError::Revoked | GrantError::Denied)
    ));
}

#[tokio::test]
async fn turn_approval_expires_and_keeps_broker_role_grants_disjoint() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);

    let turn_grants = ApprovalPermissions::for_role(&account, ApprovalRole::Turn).unwrap();
    let source_grants = ApprovalPermissions::for_role(&account, ApprovalRole::Source).unwrap();
    let launch_grants = ApprovalPermissions::for_role(&account, ApprovalRole::Launch).unwrap();
    let primary_grants = ApprovalPermissions::for_role(&account, ApprovalRole::Primary).unwrap();
    let reader_grants = ApprovalPermissions::for_role(&account, ApprovalRole::ReadOnly).unwrap();
    let turn_subject = format!("{}.model-access.approvals.turn.*", account.as_str());
    let source_subject = format!("{}.model-access.approvals.source.*", account.as_str());
    let launch_subject = format!("{}.model-access.approvals.launch.*", account.as_str());
    let primary_subject = format!("{}.model-access.approvals.primary.*", account.as_str());
    assert!(turn_grants.publish_allow().contains(&turn_subject));
    assert!(!turn_grants.publish_allow().contains(&source_subject));
    assert!(!turn_grants.publish_allow().contains(&launch_subject));
    assert!(!turn_grants.publish_allow().contains(&primary_subject));
    assert!(!source_grants.publish_allow().contains(&turn_subject));
    assert!(!launch_grants.publish_allow().contains(&turn_subject));
    assert!(!primary_grants.publish_allow().contains(&turn_subject));
    assert!(
        reader_grants
            .publish_allow()
            .iter()
            .all(|subject| !subject.contains(".model-access.approvals."))
    );
    assert_eq!(
        turn_grants.inbox_prefix(),
        format!("_INBOX.{}.approvals.turn", account.as_str())
    );

    let mut parts = turn_parts(&turn_for(&account, &launch).pins);
    parts.turn_id = "turn-expiry".into();
    let short_lived = TurnAccessPins {
        tenant: account.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    };
    let soon = now_ms() + 2000;
    approvals.approve_turn(&short_lived, soon).await.unwrap();
    let expiring = approvals.watch_turn(short_lived.clone()).await.unwrap();
    let lease = expiring.into_authorized(&account, &short_lived.pins).unwrap();
    tokio::time::timeout(LIVE_TIMEOUT, lease.withdrawn())
        .await
        .expect("expired turn lease must withdraw within the bounded timeout");
    assert!(lease.require_live().is_err());
    assert!(Instant::now() >= lease.deadline());
    assert!(matches!(
        approvals.watch_turn(short_lived).await,
        Err(GrantError::Expired)
    ));
}

#[tokio::test]
async fn exact_retry_recovers_revision_but_replayed_bytes_cannot_undo_revocation() {
    let account = tenant();
    let (server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let js = server.jetstream().await;
    let replacement = AttemptApprovals::open(&js, account.clone()).await.unwrap();
    let (left, right) = tokio::join!(
        approvals.approve_launch(&launch, FAR_FUTURE_MS),
        replacement.approve_launch(&launch, FAR_FUTURE_MS)
    );
    let revision = left.unwrap();
    assert_eq!(right.unwrap(), revision);
    assert!(matches!(
        replacement.approve_launch(&launch, FAR_FUTURE_MS + 1).await,
        Err(GrantError::Replay)
    ));
    let mut changed = launch.clone();
    changed.start_digest[0] ^= 1;
    assert!(matches!(
        replacement.revoke_launch(&changed, revision).await,
        Err(GrantError::Denied)
    ));
    let stream = js.get_stream(APPROVAL_STREAM).await.unwrap();
    assert_eq!(stream.cached_info().state.messages, 1);
    let first = stream.get_raw_message(revision).await.unwrap();
    let watched = approvals.watch_launch(launch.clone()).await.unwrap();
    replacement.revoke_launch(&launch, revision).await.unwrap();
    js.publish(first.subject, first.payload).await.unwrap().await.unwrap();
    wait_withdrawn(watched.live).await;
    let reopened = AttemptApprovals::open(&js, account).await.unwrap();
    assert!(matches!(reopened.watch_launch(launch).await, Err(GrantError::Revoked)));
}

#[tokio::test]
async fn wait_for_turn_resolves_a_live_grant_without_waiting() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let turn = turn_for(&account, &launch_for(&account));
    approvals.approve_turn(&turn, FAR_FUTURE_MS).await.unwrap();

    let started = Instant::now();
    let watched = approvals.wait_for_turn(turn.clone()).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(4));
    let lease = watched.into_authorized(&account, &turn.pins).unwrap();
    lease.require_live().unwrap();
}

#[tokio::test]
async fn wait_for_turn_accepts_a_just_in_time_exact_grant() {
    let account = tenant();
    let (server, reader) = open_approvals(&account).await;
    let issuer = AttemptApprovals::open(&server.jetstream().await, account.clone())
        .await
        .unwrap();
    let turn = turn_for(&account, &launch_for(&account));

    assert!(matches!(reader.watch_turn(turn.clone()).await, Err(GrantError::Denied)));

    let pending = turn.clone();
    let wait = tokio::spawn(async move { reader.wait_for_turn(pending).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    issuer.approve_turn(&turn, FAR_FUTURE_MS).await.unwrap();
    let watched = wait.await.unwrap().unwrap();
    let lease = watched.into_authorized(&account, &turn.pins).unwrap();
    lease.require_live().unwrap();
}

#[tokio::test]
async fn wait_for_turn_times_out_only_while_the_exact_key_stays_absent() {
    let account = tenant();
    let (_server, approvals) = open_approvals(&account).await;
    let turn = turn_for(&account, &launch_for(&account));

    let started = Instant::now();
    assert!(matches!(
        approvals.wait_for_turn(turn.clone()).await,
        Err(GrantError::Denied)
    ));
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(5));
    assert!(elapsed < Duration::from_secs(7));
    assert!(matches!(approvals.watch_turn(turn).await, Err(GrantError::Denied)));
}

#[tokio::test]
async fn wait_for_turn_rejects_tombstones_mismatches_expiry_and_stream_loss_without_waiting() {
    let account = tenant();
    let (server, approvals) = open_approvals(&account).await;
    let launch = launch_for(&account);
    let turn = turn_for(&account, &launch);

    let revision = approvals.approve_turn(&turn, FAR_FUTURE_MS).await.unwrap();
    approvals.revoke_turn(&turn, revision).await.unwrap();
    let started = Instant::now();
    assert!(matches!(
        approvals.wait_for_turn(turn.clone()).await,
        Err(GrantError::Revoked)
    ));
    assert!(started.elapsed() < Duration::from_secs(4));

    let mut parts = turn_parts(&turn.pins);
    parts.turn_id = "turn-mismatch".into();
    let other = TurnAccessPins {
        tenant: account.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    };
    approvals.approve_turn(&other, FAR_FUTURE_MS).await.unwrap();
    let mut wrong = turn_parts(&other.pins);
    wrong.prompt_text_digest[0] ^= 1;
    let mismatched = TurnAccessPins {
        tenant: account.clone(),
        pins: ManagedTurnPins::new(wrong).unwrap(),
    };
    let started = Instant::now();
    assert!(matches!(
        approvals.wait_for_turn(mismatched).await,
        Err(GrantError::Denied)
    ));
    assert!(started.elapsed() < Duration::from_secs(4));

    let mut parts = turn_parts(&turn.pins);
    parts.turn_id = "turn-expired-wait".into();
    let short_lived = TurnAccessPins {
        tenant: account.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    };
    approvals.approve_turn(&short_lived, now_ms() + 200).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let started = Instant::now();
    assert!(matches!(
        approvals.wait_for_turn(short_lived).await,
        Err(GrantError::Expired)
    ));
    assert!(started.elapsed() < Duration::from_secs(4));

    let mut parts = turn_parts(&turn.pins);
    parts.turn_id = "turn-stream-loss".into();
    let lost = TurnAccessPins {
        tenant: account.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    };
    let js = server.jetstream().await;
    js.delete_stream(APPROVAL_STREAM).await.unwrap();
    let started = Instant::now();
    assert!(matches!(
        approvals.wait_for_turn(lost).await,
        Err(GrantError::Unavailable)
    ));
    assert!(started.elapsed() < Duration::from_secs(4));
}
