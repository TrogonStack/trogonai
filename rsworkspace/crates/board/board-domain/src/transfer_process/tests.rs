use super::*;
use trogon_decider_testing::terminal_reason;
use trogonai_board_issues_proto::v1::{TransferRejection, TransferReservationsCancelled};

fn event(value: Event) -> TransferProcessEvent {
    TransferProcessEvent { event: Some(value) }
}

#[test]
fn progress_rejects_a_lock_for_another_transfer_before_execution() {
    let id = TransferId::parse("a".repeat(64)).unwrap();
    let lock = TransferLock {
        transfer_id: "b".repeat(64),
        ..Default::default()
    };
    assert!(matches!(
        RecordTransferProgress::new(&id, Event::Started(Box::new(lock))),
        Err(ProcessError::Conflict)
    ));
}

#[test]
fn rejection_replay_requires_every_subject_and_its_original_digest() {
    let id = "a".repeat(64);
    let lock = TransferLock {
        transfer_id: id.clone(),
        ..Default::default()
    };
    let rejection = TransferRejection {
        transfer_id: id.clone(),
        ..Default::default()
    };
    let decision = TransferDecision {
        decision: Some(rejection.clone().into()),
    };
    let effects: Vec<_> = [
        TransferStep::SourceRejected,
        TransferStep::SourceUnlocked,
        TransferStep::ContentDiscarded,
    ]
    .into_iter()
    .map(|step| TransferEffectConfirmed {
        step,
        board: "source".into(),
        subject: "subject".into(),
        input_digest: vec![1; 32],
    })
    .collect();
    let started = event(Event::Started(Box::new(lock)));
    let planned = event(Event::Decided(Box::new(TransferProcessDecision {
        decision: decision.clone().into(),
        required_effects: effects.clone(),
    })));
    let completed = event(Event::Completed(Box::new(decision)));
    let mut state = TransferProcess::default()
        .evolve(&started)
        .unwrap()
        .evolve(&planned)
        .unwrap();
    assert_eq!(state.clone().evolve(&completed).unwrap_err(), ProcessError::OutOfOrder);
    assert_eq!(state.validate_confirmation(&effects[1]), Err(ProcessError::OutOfOrder));
    for effect in &effects {
        state = state
            .evolve(&event(Event::Confirmed(Box::new(effect.clone()))))
            .unwrap();
        assert_eq!(state.validate_confirmation(effect), Err(ProcessError::AlreadyRecorded));
        let mut divergent = effect.clone();
        divergent.input_digest[0] = 2;
        assert_eq!(state.validate_confirmation(&divergent), Err(ProcessError::Conflict));
    }
    let finished = state.evolve(&completed).unwrap();
    assert_eq!(terminal_reason(&finished), None);
    let cancellation = TransferReservationsCancelled {
        decision: rejection.into(),
    };
    let finished = finished.evolve(&event(cancellation.into())).unwrap();
    assert_eq!(terminal_reason(&finished), Some(IssueTransferTerminalReason::Rejected));
    let id = TransferId::parse(id).unwrap();
    let command = RecordTransferProgress::new(&id, completed.event.clone().unwrap()).unwrap();
    finished.verify_recorded(&command).unwrap();
    let mut divergent = effects[0].clone();
    divergent.input_digest[0] = 2;
    assert_eq!(
        finished.verify_recorded(&RecordTransferProgress::new(&id, Event::Confirmed(Box::new(divergent))).unwrap()),
        Err(ProcessError::Conflict)
    );
    assert_eq!(finished.evolve(&completed).unwrap_err(), ProcessError::AlreadyRecorded);
}
