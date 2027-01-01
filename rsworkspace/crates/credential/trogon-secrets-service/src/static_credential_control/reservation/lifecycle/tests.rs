use trogon_decider_runtime::{CommandError, CommandExecution, DecisionError, Evolve as _, InMemoryStore};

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
    CommandExecution::new(&store, &acceptance)
        .execute()
        .await
        .expect("accept");
    CommandExecution::new(&store, &claim(stream_id, b"first-owner", 100))
        .execute()
        .await
        .expect("claim");
    assert!(matches!(
        CommandExecution::new(&store, &claim(stream_id, b"second-owner", 129))
            .execute()
            .await,
        Err(CommandError::Decision(DecisionError::Rejected(LifecycleError::Busy)))
    ));
    CommandExecution::new(&store, &claim(stream_id, b"second-owner", 130))
        .execute()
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
        CommandExecution::new(&store, &stale_settlement).execute().await,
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
    let execution = CommandExecution::new(&store, &settlement)
        .execute()
        .await
        .expect("settle");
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
    let recorded = CommandExecution::new(&store, &import).execute().await.expect("import");
    assert_eq!(recorded.state.present(), Some(&import.snapshot));
    assert_eq!(
        recorded.terminal_reason,
        Some(StaticCredentialReservationTerminalReason::Committed)
    );
    let reclaim = claim(stream_id, b"later-owner", 100);
    assert!(matches!(
        CommandExecution::new(&store, &reclaim).execute().await,
        Err(CommandError::Decision(DecisionError::Terminal {
            state,
            reason: StaticCredentialReservationTerminalReason::Committed,
        })) if state == recorded.state
    ));
    let event = LifecycleEvent::Updated(Box::new(reclaim.transition));
    assert_eq!(recorded.state.evolve(&event), Err(LifecycleError::Settled));
    assert!(CommandExecution::new(&store, &import).execute().await.is_err());
}
