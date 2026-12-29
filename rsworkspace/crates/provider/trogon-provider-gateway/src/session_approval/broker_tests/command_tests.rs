//! Real JetStream coverage for scheduler start, exit-observer end/recovered_exit, and turn.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use buffa::Message as _;
use serde_json::json;
use trogon_model_access::provider_connection::validation::session::{
    ApprovalRole, EndCommandPins, RecoveredExitPins, StartCommandPins, TurnAccessPins,
};
use trogon_secrets_client::TenantAccount;
use trogon_session_store::wire;

use super::super::pins::{self, Decision};
use super::constants::{ATTEMPT, FAR_FUTURE_MS, LIVE_TIMEOUT, NAMESPACE, SESSION_ID};
use super::fixture::{
    Fixture, approve, approve_err, assert_closed, assert_refused, assert_watch_closed, assert_watch_denied, revoke,
    revoke_err,
};

fn hex32(byte: u8) -> String {
    hex::encode([byte; 32])
}

fn principal(kind: &str, id: &str) -> serde_json::Value {
    json!({"kind": kind, "id": id})
}

fn start_bytes(session_id: &str, attempt: &str) -> Vec<u8> {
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

fn end_bytes(session_id: &str, attempt: &str) -> Vec<u8> {
    let mut command = wire::EndExecutionAttempt {
        session_id: session_id.into(),
        execution_attempt_id: attempt.into(),
        outcome: wire::AttemptOutcome::ATTEMPT_OUTCOME_TERMINATED.into(),
        ..Default::default()
    };
    command.ended_at.get_or_insert_default().seconds = 2;
    command.encode_to_vec()
}

fn envelope(tenant: &TenantAccount, session_id: &str, decision: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "tenant": tenant.as_str(),
        "namespace": NAMESPACE,
        "session_id": session_id,
        "decision": decision
    }))
    .unwrap()
}

fn start_decision(tenant: &TenantAccount) -> Decision {
    let original = STANDARD.encode(start_bytes(SESSION_ID, ATTEMPT));
    pins::parse(
        &envelope(
            tenant,
            SESSION_ID,
            json!({
                "start": {
                    "attempt": ATTEMPT,
                    "caller": principal("service", "executor"),
                    "original_base64": original
                }
            }),
        ),
        tenant,
        ApprovalRole::Scheduler,
    )
    .expect("start pins")
}

fn end_decision(tenant: &TenantAccount, session_id: &str) -> Decision {
    let original = STANDARD.encode(end_bytes(session_id, ATTEMPT));
    pins::parse(
        &envelope(
            tenant,
            session_id,
            json!({
                "end": {
                    "attempt": ATTEMPT,
                    "caller": principal("service", "executor"),
                    "original_base64": original
                }
            }),
        ),
        tenant,
        ApprovalRole::ExitObserver,
    )
    .expect("end pins")
}

fn recovered_decision(tenant: &TenantAccount, session_id: &str) -> Decision {
    let original = STANDARD.encode(end_bytes(session_id, ATTEMPT));
    pins::parse(
        &envelope(
            tenant,
            session_id,
            json!({
                "recovered_exit": {
                    "attempt": ATTEMPT,
                    "caller": principal("service", "executor"),
                    "original_base64": original,
                    "start_digest": hex32(1)
                }
            }),
        ),
        tenant,
        ApprovalRole::ExitObserver,
    )
    .expect("recovered_exit pins")
}

fn turn_decision(tenant: &TenantAccount, prompt_byte: u8) -> Decision {
    pins::parse(
        &envelope(
            tenant,
            SESSION_ID,
            json!({
                "turn": {
                    "caller": principal("person", "reader"),
                    "outcome_writer": principal("service", "writer"),
                    "plan_digest": hex32(8),
                    "execution_attempt_id": ATTEMPT,
                    "started_digest": hex32(1),
                    "turn_id": "turn-one",
                    "user_message_id": "user-one",
                    "assistant_message_id": "assistant-one",
                    "prompt_text_digest": hex32(prompt_byte)
                }
            }),
        ),
        tenant,
        ApprovalRole::Turn,
    )
    .expect("turn pins")
}

fn start_pins(decision: &Decision) -> StartCommandPins {
    let Decision::Start(pins) = decision else {
        panic!("expected start decision");
    };
    (**pins).clone()
}

fn end_pins(decision: &Decision) -> EndCommandPins {
    let Decision::End(pins) = decision else {
        panic!("expected end decision");
    };
    (**pins).clone()
}

fn recovered_pins(decision: &Decision) -> RecoveredExitPins {
    let Decision::RecoveredExit(pins) = decision else {
        panic!("expected recovered_exit decision");
    };
    (**pins).clone()
}

fn turn_pins(decision: &Decision) -> TurnAccessPins {
    let Decision::Turn(pins) = decision else {
        panic!("expected turn decision");
    };
    (**pins).clone()
}

#[tokio::test]
async fn start_end_and_recovered_exit_publish_deny_mismatch_and_withdraw() {
    let fixture = Fixture::start().await;
    let account = &fixture.tenant;
    let reader = fixture.reader_approvals().await;

    let history = fixture.scheduler_approvals().await;
    let start = start_decision(account);
    let start_pins = start_pins(&start);
    assert_watch_denied(reader.watch_start(start_pins.clone()).await);
    let mut malformed = start_pins.clone();
    malformed.original = vec![0xff];
    assert_refused(approve_err(&history, &Decision::Start(Box::new(malformed)), FAR_FUTURE_MS).await);
    let mut mismatched = start_pins.clone();
    mismatched.original = start_bytes("another", ATTEMPT);
    assert_refused(approve_err(&history, &Decision::Start(Box::new(mismatched)), FAR_FUTURE_MS).await);
    let start_revision = approve(&history, &start, FAR_FUTURE_MS).await;
    assert!(start_revision > 0);
    assert_eq!(approve(&history, &start, FAR_FUTURE_MS).await, start_revision);
    assert_refused(approve_err(&history, &start, FAR_FUTURE_MS + 1).await);

    let mut substituted = start_pins.clone();
    let mut command = wire::StartExecutionAttempt::decode_from_slice(&substituted.original).unwrap();
    command.attempt_number += 1;
    substituted.original = command.encode_to_vec();
    assert_watch_denied(reader.watch_start(substituted).await);
    reader.watch_start(start_pins.clone()).await.unwrap();

    assert_eq!(revoke(&history, &start, start_revision).await, start_revision);
    assert_watch_closed(reader.watch_start(start_pins).await);
    assert_closed(approve_err(&history, &start, FAR_FUTURE_MS).await);

    let history = fixture.exit_approvals().await;
    let end = end_decision(account, SESSION_ID);
    let end_pins = end_pins(&end);
    let end_revision = approve(&history, &end, FAR_FUTURE_MS).await;
    assert_eq!(approve(&history, &end, FAR_FUTURE_MS).await, end_revision);
    let competing = recovered_decision(account, SESSION_ID);
    assert_refused(approve_err(&history, &competing, FAR_FUTURE_MS).await);
    assert_refused(revoke_err(&history, &competing, end_revision).await);
    let mut substituted_end = end_pins.clone();
    let mut command = wire::EndExecutionAttempt::decode_from_slice(&substituted_end.original).unwrap();
    command.detail = Some("changed".into());
    substituted_end.original = command.encode_to_vec();
    assert_watch_denied(reader.watch_end(substituted_end).await);
    reader.watch_end(end_pins.clone()).await.unwrap();
    assert_eq!(revoke(&history, &end, end_revision).await, end_revision);
    assert_watch_closed(reader.watch_end(end_pins).await);
    assert_closed(revoke_err(&history, &end, end_revision).await);

    let recovered = recovered_decision(account, "recovered");
    let recovered_pins = recovered_pins(&recovered);
    let recovered_revision = approve(&history, &recovered, FAR_FUTURE_MS).await;
    assert_eq!(approve(&history, &recovered, FAR_FUTURE_MS).await, recovered_revision);
    let competing = end_decision(account, "recovered");
    assert_refused(approve_err(&history, &competing, FAR_FUTURE_MS).await);
    assert_refused(revoke_err(&history, &competing, recovered_revision).await);
    let mut wrong_digest = recovered_pins.clone();
    wrong_digest.start_digest[0] ^= 1;
    assert_watch_denied(reader.watch_recovered_exit(wrong_digest).await);
    let mut tampered = recovered_pins.clone();
    let mut command = wire::EndExecutionAttempt::decode_from_slice(&tampered.end.original).unwrap();
    command.detail = Some("changed".into());
    tampered.end.original = command.encode_to_vec();
    assert_watch_denied(reader.watch_recovered_exit(tampered).await);
    reader.watch_recovered_exit(recovered_pins.clone()).await.unwrap();
    assert_eq!(
        revoke(&history, &recovered, recovered_revision).await,
        recovered_revision
    );
    assert_watch_closed(reader.watch_recovered_exit(recovered_pins).await);
    assert_closed(approve_err(&history, &recovered, FAR_FUTURE_MS).await);
}

#[tokio::test]
async fn turn_publishes_denies_prompt_digest_change_and_withdraws() {
    let fixture = Fixture::start().await;
    let account = &fixture.tenant;
    let reader = fixture.reader_approvals().await;

    let history = fixture.turn_approvals().await;
    let turn = turn_decision(account, 10);
    let pins = turn_pins(&turn);
    assert_watch_denied(reader.watch_turn(pins.clone()).await);

    let revision = approve(&history, &turn, FAR_FUTURE_MS).await;
    assert!(revision > 0);
    assert_eq!(approve(&history, &turn, FAR_FUTURE_MS).await, revision);
    assert_refused(approve_err(&history, &turn, FAR_FUTURE_MS + 1).await);

    let other = turn_pins(&turn_decision(account, 11));
    assert_ne!(other.pins.prompt_text_digest(), pins.pins.prompt_text_digest());
    assert_watch_denied(reader.watch_turn(other).await);

    let watched = reader.watch_turn(pins.clone()).await.unwrap();

    assert_eq!(revoke(&history, &turn, revision).await, revision);
    tokio::time::timeout(LIVE_TIMEOUT, watched.withdrawn())
        .await
        .expect("revoked turn lease must withdraw within the bounded timeout");
    assert_watch_closed(reader.watch_turn(pins).await);
    assert_closed(approve_err(&history, &turn, FAR_FUTURE_MS).await);
    assert_closed(revoke_err(&history, &turn, revision).await);
}
