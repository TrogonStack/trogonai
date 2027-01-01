use trogon_decider_runtime::{CommandError, DeciderRuntime, DecisionError, Evolve as _, InMemoryStore, Native};

use super::{
    AcceptReservation, ControlRequestPhase, ControlRequestRecord, ImportLegacyReservation, LifecycleError,
    LifecycleEvent, ReservationSnapshot, ReservationState, ReservationTransition, SecretRef,
    StaticCredentialReservationTerminalReason, UpdateReservation,
};

fn snapshot(phase: ControlRequestPhase, state: ReservationState) -> ReservationSnapshot {
    ReservationSnapshot {
        candidate: SecretRef {
            id: "candidate-reference".to_owned(),
        },
        receipt: ControlRequestRecord {
            phase: phase.into(),
            ..Default::default()
        },
        state,
    }
}

fn claim(stream_id: &str, owner: &[u8], now_seconds: i64) -> UpdateReservation {
    UpdateReservation::new(
        stream_id.to_owned(),
        ReservationTransition::Claim {
            owner: owner.to_vec(),
            now_seconds,
            expires_at: now_seconds + 30,
        },
    )
    .expect("valid reservation command")
}

#[test]
fn reservation_commands_reject_invalid_input_without_loading_a_snapshot() {
    let invalid = snapshot(ControlRequestPhase::Committed, ReservationState::Accepted);
    assert!(matches!(
        AcceptReservation::new("reservation".to_owned(), invalid.clone()),
        Err(LifecycleError::InvalidTransition)
    ));
    assert!(matches!(
        ImportLegacyReservation::new("reservation".to_owned(), invalid),
        Err(LifecycleError::InvalidTransition)
    ));
    let invalid_claim = ReservationTransition::Claim {
        owner: b"owner".to_vec(),
        now_seconds: 50,
        expires_at: 50,
    };
    assert!(matches!(
        UpdateReservation::new("reservation".to_owned(), invalid_claim),
        Err(LifecycleError::InvalidTransition)
    ));
}

#[tokio::test]
async fn expired_claim_cannot_settle_after_takeover() {
    let store = InMemoryStore::default();
    let stream_id = "static-reservation";
    let acceptance = AcceptReservation::new(
        stream_id.to_owned(),
        snapshot(ControlRequestPhase::Accepted, ReservationState::Accepted),
    )
    .expect("valid reservation command");
    let runtime = DeciderRuntime::new(&store, Native);
    runtime.execute(&acceptance).await.expect("accept");
    runtime
        .execute(&claim(stream_id, b"first-owner", 100))
        .await
        .expect("claim");
    assert!(matches!(
        runtime.execute(&claim(stream_id, b"second-owner", 129)).await,
        Err(CommandError::Decision(DecisionError::Rejected(LifecycleError::Busy)))
    ));
    runtime
        .execute(&claim(stream_id, b"second-owner", 130))
        .await
        .expect("take over at expiry");

    let receipt = ControlRequestRecord {
        phase: ControlRequestPhase::Committed.into(),
        ..acceptance.snapshot.receipt
    };
    let stale_settlement = UpdateReservation::new(
        stream_id.to_owned(),
        ReservationTransition::Settle {
            owner: b"first-owner".to_vec(),
            receipt: receipt.clone(),
        },
    )
    .expect("valid reservation command");
    assert!(matches!(
        runtime.execute(&stale_settlement).await,
        Err(CommandError::Decision(DecisionError::Rejected(
            LifecycleError::OwnerMismatch
        )))
    ));
    let settlement = UpdateReservation::new(
        stream_id.to_owned(),
        ReservationTransition::Settle {
            owner: b"second-owner".to_vec(),
            receipt,
        },
    )
    .expect("valid reservation command");
    let execution = runtime.execute(&settlement).await.expect("settle");
    assert_eq!(
        execution.terminal_reason,
        Some(StaticCredentialReservationTerminalReason::Committed)
    );
    assert_eq!(
        execution.state.present().expect("present").state,
        ReservationState::Settled
    );
}

#[tokio::test]
async fn imported_terminal_reservation_replays_without_reclaiming() {
    let store = InMemoryStore::default();
    let stream_id = "legacy-static-reservation";
    let import = ImportLegacyReservation::new(
        stream_id.to_owned(),
        snapshot(ControlRequestPhase::Committed, ReservationState::Settled),
    )
    .expect("valid reservation command");
    let runtime = DeciderRuntime::new(&store, Native);
    let recorded = runtime.execute(&import).await.expect("import");
    assert_eq!(recorded.state.present(), Some(&import.snapshot));
    assert_eq!(
        recorded.terminal_reason,
        Some(StaticCredentialReservationTerminalReason::Committed)
    );
    let reclaim = claim(stream_id, b"later-owner", 100);
    assert!(matches!(
        runtime.execute(&reclaim).await,
        Err(CommandError::Decision(DecisionError::Terminal {
            state,
            reason: StaticCredentialReservationTerminalReason::Committed,
        })) if state == recorded.state
    ));
    let event = LifecycleEvent::Updated(Box::new(reclaim.transition));
    assert_eq!(recorded.state.evolve(&event), Err(LifecycleError::Settled));
    assert!(runtime.execute(&import).await.is_err());
}
