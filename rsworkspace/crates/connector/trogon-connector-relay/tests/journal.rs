#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::{Duration, SystemTime};

use trogon_connector_relay::journal::{
    FenceOwner, NONCE_RETENTION_SAFETY_MARGIN, NoncePruneRefusal, NonceRetention, RESTORE_FENCE_BUCKET,
    RelayAuditEvent, RestoreFence, RestoreFenceError,
};
use trogon_connector_relay::{
    AcceptanceAcknowledgement, ClaimInvocation, DeciderJournal, RecordAcceptance, RecordSendIntent, RecordTerminal,
    RelayCommandError, RelayCompletionDetails, RelayInvocationKey, RelayInvocationTerminalReason, RelayJournal,
    RelayJournalError, RelayPhase, protected_relay_stream_config, provision_jetstream_journal,
};
use trogon_decider_runtime::{DeciderRuntime, DecisionError, InMemoryStore, Native};
use trogon_decider_testing::evaluate_decision;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{AuditCorrelationId, InvocationId};

fn key() -> RelayInvocationKey {
    RelayInvocationKey::new("tenant-1", "project-1", "grant-1", "invocation-1").unwrap()
}

fn acknowledgement() -> AcceptanceAcknowledgement {
    AcceptanceAcknowledgement::from_durable_ack(
        "connection-proxy-audit-v1/acceptance",
        "connection-audit",
        1,
        InvocationId {
            value: "invocation-1".to_owned(),
        },
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
    )
    .unwrap()
}

#[tokio::test]
async fn records_the_durable_invocation_history() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 7).unwrap())
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().phase(), RelayPhase::Claimed);

    journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 7, acknowledgement()).unwrap())
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().phase(), RelayPhase::Audited);

    let position = journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 7).unwrap())
        .await
        .unwrap();
    assert_eq!(position.as_u64(), 3);
    assert_eq!(journal.load(&key).await.unwrap().phase(), RelayPhase::SendIntent);

    let terminal = RelayCompletionDetails::Completed {
        result: "upstream".to_owned(),
        response_bytes: 42,
    };
    journal
        .record_terminal(RecordTerminal::new(key.clone(), 7, terminal.clone()).unwrap())
        .await
        .unwrap();
    let state = journal.load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::Completed);
    let completion = state.completion().expect("recorded completion");
    assert_eq!(completion.details, terminal);
    assert_eq!(completion.event_id, key.completion_event_id());
    assert_eq!(state.binding_id(), Some("binding-1"));
    assert_eq!(state.owner_fence(), 7);
    assert_eq!(
        state.acceptance().map(|acceptance| acceptance.event_id.as_str()),
        Some(key.acceptance_event_id().as_str())
    );
    assert_eq!(
        state
            .acceptance()
            .map(|acceptance| acceptance.acknowledged_event_id.as_str()),
        Some("connection-proxy-audit-v1/acceptance")
    );
}

#[tokio::test]
async fn terminal_admission_preserves_the_original_completion_buffer() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 7).unwrap())
        .await
        .unwrap();
    let command = RecordTerminal::new(
        key,
        7,
        RelayCompletionDetails::NotSent {
            reason: "owner fenced".to_owned(),
        },
    )
    .unwrap();
    let success = DeciderRuntime::new(journal.store(), Native)
        .execute(&command)
        .await
        .unwrap();
    assert_eq!(success.terminal_reason, Some(RelayInvocationTerminalReason::NotSent));
    let RelayCompletionDetails::NotSent { reason } = &success.state.completion().unwrap().details else {
        panic!("expected the recorded reason");
    };
    let original = reason.as_ptr();

    let DecisionError::Terminal { state, reason } = evaluate_decision(success.state, &command).unwrap_err() else {
        panic!("expected terminal admission");
    };
    assert_eq!(reason, RelayInvocationTerminalReason::NotSent);
    let RelayCompletionDetails::NotSent { reason } = &state.completion().unwrap().details else {
        panic!("expected the original completion");
    };
    assert_eq!(reason, "owner fenced");
    assert_eq!(reason.as_ptr(), original);
}

#[tokio::test]
async fn refuses_duplicate_claims_and_send_before_acceptance() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 1).unwrap())
        .await
        .unwrap();
    let duplicate = journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 1).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(duplicate, RelayJournalError::Command(_)));

    let send = journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 1).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(send, RelayJournalError::Command(_)));
}

#[tokio::test]
async fn records_not_sent_only_before_send_intent() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 1).unwrap())
        .await
        .unwrap();
    journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 1, acknowledgement()).unwrap())
        .await
        .unwrap();
    let terminal = RelayCompletionDetails::NotSent {
        reason: "fenced".to_owned(),
    };
    journal
        .record_terminal(RecordTerminal::new(key.clone(), 1, terminal.clone()).unwrap())
        .await
        .unwrap();
    let state = journal.load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
    assert_eq!(
        state.completion().map(|completion| &completion.details),
        Some(&terminal)
    );
}

#[tokio::test]
async fn jetstream_backs_the_same_history() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = protected_relay_stream_config("CONNECTOR_RELAY_JOURNAL", "connector-relay.journal").unwrap();
    let snapshots = async_nats::jetstream::kv::Config {
        bucket: "connector-relay-journal-snapshots".to_owned(),
        ..Default::default()
    };
    let restore_authority = JetStreamTestServer::start().await;
    let restore_js = restore_authority.jetstream().await;
    let restore_bucket = restore_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let restore_fence = RestoreFence::new(restore_bucket);
    restore_fence.advance().await.unwrap();
    let restore_fence = RestoreFence::open(&restore_js).await.unwrap();
    let journal = provision_jetstream_journal(&js, stream, snapshots, "connector-relay.journal", restore_fence)
        .await
        .unwrap();
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 3).unwrap())
        .await
        .unwrap();
    journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 3, acknowledgement()).unwrap())
        .await
        .unwrap();
    journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 3).unwrap())
        .await
        .unwrap();
    journal
        .record_terminal(
            RecordTerminal::new(
                key.clone(),
                3,
                RelayCompletionDetails::OutcomeUnknown {
                    reason: "lost reply".to_owned(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let state = journal.load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);
    assert_eq!(
        state.completion().map(|completion| &completion.details),
        Some(&RelayCompletionDetails::OutcomeUnknown {
            reason: "lost reply".to_owned()
        })
    );
}

#[test]
fn stream_ids_are_stable_and_subject_safe() {
    let key = key();
    let stream_id = key.stream_id();
    assert_eq!(stream_id, key.stream_id());
    assert_eq!(stream_id.len(), 64);
    assert!(stream_id.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn stable_audit_event_ids_cover_the_full_journal_key() {
    let key = key();
    let acceptance = key.acceptance_event_id();
    let completion = key.completion_event_id();
    assert!(acceptance.starts_with("connection-proxy-audit-v1/"));
    assert_eq!(acceptance.len(), "connection-proxy-audit-v1/".len() + 64);
    assert!(
        acceptance["connection-proxy-audit-v1/".len()..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    );
    assert_ne!(acceptance, completion);
    assert_eq!(acceptance, key.audit_event_id(RelayAuditEvent::Acceptance));
    assert_eq!(completion, key.audit_event_id(RelayAuditEvent::Completion));
    assert_eq!(
        acceptance,
        "connection-proxy-audit-v1/cfdaa7cb3038eb7831fb0b6dcab1e6916e6c18337c70bede9db5acb3c2159025"
    );
    assert_eq!(
        completion,
        "connection-proxy-audit-v1/2125a4ef16115d1669fa0bc0550d0894df567cbc7c0f49ad4dcc1268f138cb6d"
    );

    for other in [
        RelayInvocationKey::new("tenant-2", "project-1", "grant-1", "invocation-1").unwrap(),
        RelayInvocationKey::new("tenant-1", "project-2", "grant-1", "invocation-1").unwrap(),
        RelayInvocationKey::new("tenant-1", "project-1", "grant-2", "invocation-1").unwrap(),
        RelayInvocationKey::new("tenant-1", "project-1", "grant-1", "invocation-2").unwrap(),
    ] {
        assert_ne!(key.acceptance_event_id(), other.acceptance_event_id());
        assert_ne!(key.completion_event_id(), other.completion_event_id());
    }
}

#[tokio::test]
async fn acceptance_send_intent_and_terminal_require_the_current_owner() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 1).unwrap())
        .await
        .unwrap();

    let stale = journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 2, acknowledgement()).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(stale, RelayJournalError::Command(_)));

    journal
        .fence_owner(FenceOwner::new(key.clone(), 2).unwrap())
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().owner_fence(), 2);
    assert!(matches!(
        journal
            .fence_owner(FenceOwner::new(key.clone(), 2).unwrap())
            .await
            .unwrap_err(),
        RelayJournalError::Command(_)
    ));

    let old_acceptance = journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 1, acknowledgement()).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(old_acceptance, RelayJournalError::Command(_)));
    journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 2, acknowledgement()).unwrap())
        .await
        .unwrap();

    let old_send = journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 1).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(old_send, RelayJournalError::Command(_)));
    let position = journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 2).unwrap())
        .await
        .unwrap();
    assert_eq!(position.as_u64(), 4);

    let old_terminal = journal
        .record_terminal(
            RecordTerminal::new(
                key.clone(),
                1,
                RelayCompletionDetails::OutcomeUnknown {
                    reason: "stale".to_owned(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(old_terminal, RelayJournalError::Command(_)));
    journal
        .record_terminal(
            RecordTerminal::new(
                key.clone(),
                2,
                RelayCompletionDetails::OutcomeUnknown {
                    reason: "fenced".to_owned(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().phase(), RelayPhase::OutcomeUnknown);
}

#[tokio::test]
async fn fencing_after_send_intent_lets_only_the_replacement_finish() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 1).unwrap())
        .await
        .unwrap();
    journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 1, acknowledgement()).unwrap())
        .await
        .unwrap();
    journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 1).unwrap())
        .await
        .unwrap();

    journal
        .fence_owner(FenceOwner::new(key.clone(), 2).unwrap())
        .await
        .unwrap();
    let old_terminal = journal
        .record_terminal(
            RecordTerminal::new(
                key.clone(),
                1,
                RelayCompletionDetails::OutcomeUnknown {
                    reason: "stale".to_owned(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(old_terminal, RelayJournalError::Command(_)));

    journal
        .record_terminal(
            RecordTerminal::new(
                key.clone(),
                2,
                RelayCompletionDetails::OutcomeUnknown {
                    reason: "owner replaced after intent".to_owned(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let state = journal.load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);
    assert_eq!(state.owner_fence(), 2);
}

#[tokio::test]
async fn restore_epoch_travels_with_each_transition() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    journal
        .claim(
            ClaimInvocation::new(key.clone(), "binding-1", 1)
                .unwrap()
                .with_restore_epoch(7),
        )
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().restore_epoch(), 7);

    let stale = journal
        .record_acceptance(RecordAcceptance::new(key.clone(), 1, acknowledgement()).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(stale, RelayJournalError::Command(_)));
    journal
        .record_acceptance(
            RecordAcceptance::new(key.clone(), 1, acknowledgement())
                .unwrap()
                .with_restore_epoch(7),
        )
        .await
        .unwrap();

    let stale = journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 1).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(stale, RelayJournalError::Command(_)));
    journal
        .record_send_intent(RecordSendIntent::new(key.clone(), 1).unwrap().with_restore_epoch(7))
        .await
        .unwrap();

    journal
        .record_terminal(
            RecordTerminal::new(
                key.clone(),
                1,
                RelayCompletionDetails::OutcomeUnknown {
                    reason: "epoch checked".to_owned(),
                },
            )
            .unwrap()
            .with_restore_epoch(7),
        )
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().phase(), RelayPhase::OutcomeUnknown);
}

#[tokio::test]
async fn restore_fence_requires_an_initialized_durable_bucket() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let fence = RestoreFence::new(bucket);
    assert!(matches!(fence.current().await, Err(RestoreFenceError::Uninitialized)));
    assert!(matches!(
        RestoreFence::open(&js).await,
        Err(RestoreFenceError::Uninitialized)
    ));

    assert_eq!(fence.advance().await.unwrap(), 1);
    let opened = RestoreFence::open(&js).await.unwrap();
    assert_eq!(opened.current().await.unwrap(), 1);
}

#[tokio::test]
async fn restore_fence_refuses_journal_state_from_an_older_epoch() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = protected_relay_stream_config("CONNECTOR_RELAY_JOURNAL", "connector-relay.journal").unwrap();
    let snapshots = async_nats::jetstream::kv::Config {
        bucket: "connector-relay-journal-snapshots".to_owned(),
        ..Default::default()
    };
    let restore_authority = JetStreamTestServer::start().await;
    let restore_js = restore_authority.jetstream().await;
    let restore_bucket = restore_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let fence = RestoreFence::new(restore_bucket);
    assert_eq!(fence.advance().await.unwrap(), 1);
    let journal = provision_jetstream_journal(
        &js,
        stream,
        snapshots,
        "connector-relay.journal",
        RestoreFence::open(&restore_js).await.unwrap(),
    )
    .await
    .unwrap();
    let key = key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 7).unwrap())
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().restore_epoch(), 1);

    assert_eq!(fence.advance().await.unwrap(), 2);
    assert!(matches!(
        journal.load(&key).await.unwrap_err(),
        RelayJournalError::RestoreEpochMismatch {
            state_epoch: 1,
            current_epoch: 2
        }
    ));
    assert!(matches!(
        journal
            .record_send_intent(RecordSendIntent::new(key.clone(), 7).unwrap())
            .await
            .unwrap_err(),
        RelayJournalError::Command(_)
    ));
    assert!(matches!(
        journal
            .claim(ClaimInvocation::new(key.clone(), "binding-1", 8).unwrap())
            .await
            .unwrap_err(),
        RelayJournalError::Command(_)
    ));
}

#[test]
fn nonce_retention_requires_the_full_safety_window_and_closed_root() {
    let expiry = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let mut retention = NonceRetention::new(Some(expiry));
    let retain_until = retention.retain_until().unwrap();
    assert_eq!(retain_until, expiry + NONCE_RETENTION_SAFETY_MARGIN);
    assert_eq!(
        retention.may_prune(retain_until),
        Err(NoncePruneRefusal::ClockUncertain)
    );

    retention = retention.with_clock_synchronized(true);
    assert_eq!(
        retention.may_prune(retain_until - Duration::from_secs(1)),
        Err(NoncePruneRefusal::RetentionWindowOpen)
    );
    assert_eq!(
        retention.may_prune(retain_until),
        Err(NoncePruneRefusal::RootNotTerminal)
    );

    retention = retention.with_root_terminal(true);
    assert_eq!(retention.may_prune(retain_until), Err(NoncePruneRefusal::OwnerInFlight));
    retention = retention.with_owner_in_flight(false);
    assert_eq!(retention.may_prune(retain_until), Err(NoncePruneRefusal::RenewalOpen));
    retention = retention.with_renewal_closed(true);
    assert_eq!(
        retention.may_prune(retain_until),
        Err(NoncePruneRefusal::CompletionNotAccepted)
    );
    retention = retention.with_completion_accepted(true);
    assert_eq!(retention.may_prune(retain_until), Ok(()));

    let mut renewed = retention.clone();
    assert!(renewed.renew(expiry - Duration::from_secs(1)).is_err());
    renewed.renew(expiry + Duration::from_secs(1)).unwrap();
    assert_eq!(
        renewed.retain_until(),
        Some(expiry + Duration::from_secs(1) + NONCE_RETENTION_SAFETY_MARGIN)
    );

    let mut revoked = retention.clone();
    revoked.revoke();
    assert_eq!(revoked.may_prune(retain_until), Ok(()));
    assert!(revoked.renew(expiry + Duration::from_secs(5)).is_err());
}

#[tokio::test]
async fn claim_records_the_maximum_acknowledged_expiry_for_nonce_retention() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = key();
    let expiry = 4_000_000_000_i64;
    journal
        .claim(
            ClaimInvocation::new(key.clone(), "binding-1", 1)
                .unwrap()
                .with_max_acknowledged_expiry(expiry),
        )
        .await
        .unwrap();
    let state = journal.load(&key).await.unwrap();
    assert_eq!(state.max_acknowledged_expiry(), Some(expiry));
    assert_eq!(
        state.retain_until(),
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(expiry as u64) + NONCE_RETENTION_SAFETY_MARGIN)
    );

    let retention = NonceRetention::new(Some(SystemTime::now()))
        .with_clock_synchronized(true)
        .with_root_terminal(true)
        .with_owner_in_flight(false)
        .with_renewal_closed(true)
        .with_completion_accepted(true);
    assert_eq!(
        state.may_prune_nonce(&retention, SystemTime::now()),
        Err(NoncePruneRefusal::OwnerInFlight)
    );
}

#[test]
fn malformed_journal_commands_fail_before_execution() {
    assert!(matches!(
        ClaimInvocation::new(key(), "", 1),
        Err(RelayCommandError::MissingBinding)
    ));
    assert!(matches!(
        RecordSendIntent::new(key(), 0),
        Err(RelayCommandError::MissingOwnerFence)
    ));
    assert!(matches!(
        RecordTerminal::new(key(), 1, RelayCompletionDetails::NotSent { reason: String::new() }),
        Err(RelayCommandError::MissingResult)
    ));
    let not_sent = RecordTerminal::new(
        key(),
        1,
        RelayCompletionDetails::NotSent {
            reason: "rejected".to_owned(),
        },
    )
    .unwrap();
    assert!(matches!(
        not_sent.with_provider_status(200),
        Err(RelayCommandError::InvalidProviderStatus)
    ));
    let completed = RecordTerminal::new(
        key(),
        1,
        RelayCompletionDetails::Completed {
            result: "response".to_owned(),
            response_bytes: 1,
        },
    )
    .unwrap();
    assert!(matches!(
        completed.with_provider_status(100),
        Err(RelayCommandError::InvalidProviderStatus)
    ));
}
