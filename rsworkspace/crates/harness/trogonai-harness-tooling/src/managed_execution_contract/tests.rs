use super::{
    Admission, CancellationDecision, CancellationPoint, CompletionBarrier, DEFAULT_WAIT_CEILING_MS,
    DEFAULT_YIELD_TIME_MS, DeliveryState, Event, MAX_LIVE_ENTRIES, OutputRange, PrepareDeliveryError, Presentation,
    Reservation, State, TerminalState, TombstoneError, UnknownReservation, cancellation_decision, decide_admission,
    initial_presentation, transition,
};
use crate::command_contract::CommandStatus;

#[test]
fn completion_requires_process_status_and_output_drain_in_either_order() {
    let status = CommandStatus::ExitCode(0);
    let mut first = transition(
        State::Running,
        CompletionBarrier::default(),
        Event::ProcessTerminated(status),
    );
    assert!(!first.state.is_terminal());
    first = transition(first.state, first.barrier, Event::OutputDrained);
    assert!(first.state.is_terminal());

    let mut second = transition(State::Running, CompletionBarrier::default(), Event::OutputDrained);
    assert!(!second.state.is_terminal());
    second = transition(second.state, second.barrier, Event::ProcessTerminated(status));
    assert!(second.state.is_terminal());
}

#[test]
fn stop_is_idempotent_and_terminal_states_absorb_later_effects() {
    let mut current = transition(State::Running, CompletionBarrier::default(), Event::StopRequested);
    assert_eq!(current.state, State::Stopping);
    current = transition(current.state, current.barrier, Event::StopRequested);
    assert_eq!(current.state, State::Stopping);
    current = transition(
        current.state,
        current.barrier,
        Event::ProcessTerminated(CommandStatus::Signal(15)),
    );
    assert!(!current.state.is_terminal());
    current = transition(current.state, current.barrier, Event::OutputDrained);
    assert_eq!(current.state, State::Stopped(Some(CommandStatus::Signal(15))));
    let absorbed = transition(current.state, current.barrier, Event::BackendLost);
    assert_eq!(absorbed, current);
}

#[test]
fn capacity_and_zero_yield_decisions_happen_before_effects() {
    assert_eq!(MAX_LIVE_ENTRIES, 64);
    assert_eq!(decide_admission(MAX_LIVE_ENTRIES - 1), Admission::Admit);
    assert_eq!(decide_admission(MAX_LIVE_ENTRIES), Admission::CapacityExhausted);
    assert_eq!(initial_presentation(0), Presentation::ReturnRunning);
    assert_eq!(initial_presentation(1), Presentation::ObserveInitially);
}

#[test]
fn managed_execution_defaults_preserve_ordinary_and_interactive_observation_windows() {
    assert_eq!(DEFAULT_YIELD_TIME_MS, 30_000);
    assert_eq!(DEFAULT_WAIT_CEILING_MS, 5_000);
}

#[test]
fn delivery_reservation_prevents_duplicate_output_and_cancellation_does_not_commit() {
    let initial = DeliveryState {
        committed: 3,
        reservation: None,
    };
    let reserved = initial.prepare(11, 9).expect("range can be reserved");
    assert_eq!(reserved.prepare(12, 9), Err(PrepareDeliveryError::ExecutionBusy));
    let cancelled = reserved.cancel(11).expect("owner can cancel");
    assert_eq!(cancelled.committed, 3);
    let replayed = cancelled.prepare(12, 9).expect("range can be replayed");
    assert_eq!(
        replayed.reservation.map(|reservation| reservation.range),
        Some(OutputRange { start: 3, end: 9 })
    );
    let committed = replayed.commit(12).expect("owner can commit");
    assert_eq!(committed.committed, 9);
}

#[test]
fn cancellation_distinguishes_unpublished_work_from_observation() {
    assert_eq!(
        cancellation_decision(CancellationPoint::BeforeSpawn),
        CancellationDecision::NoProcessEffect
    );
    assert_eq!(
        cancellation_decision(CancellationPoint::AfterSpawnBeforePublication),
        CancellationDecision::StopAndJoinUnpublished
    );
    assert_eq!(
        cancellation_decision(CancellationPoint::PublishedWait),
        CancellationDecision::DetachWaiter
    );
}

#[test]
fn tombstones_contain_terminal_facts_without_authority() {
    let tombstone = State::Completed(CommandStatus::ExitCode(0))
        .to_tombstone(DeliveryState {
            committed: 17,
            reservation: None,
        })
        .expect("terminal state without delivery can be compacted");
    assert_eq!(tombstone.terminal_state, TerminalState::Completed);
    assert_eq!(tombstone.status, Some(CommandStatus::ExitCode(0)));
    assert_eq!(tombstone.delivered_output_end, 17);
    assert_eq!(
        State::Completed(CommandStatus::ExitCode(0)).to_tombstone(DeliveryState {
            committed: 0,
            reservation: Some(Reservation {
                waiter_id: 1,
                range: OutputRange { start: 0, end: 1 },
            }),
        }),
        Err(TombstoneError::DeliveryPending)
    );
    assert_eq!(
        State::Running.to_tombstone(DeliveryState::default()),
        Err(TombstoneError::NotTerminal)
    );
}

#[test]
fn prepare_rejects_an_observed_end_before_committed_output() {
    assert_eq!(
        DeliveryState {
            committed: 4,
            reservation: None,
        }
        .prepare(1, 3),
        Err(PrepareDeliveryError::InvalidOutputRange)
    );
}

#[test]
fn commit_rejects_missing_and_foreign_reservations() {
    assert_eq!(DeliveryState::default().commit(1), Err(UnknownReservation));
    let reserved = DeliveryState::default().prepare(1, 4).expect("range can be reserved");
    assert_eq!(reserved.commit(2), Err(UnknownReservation));
}

#[test]
fn cancel_rejects_missing_and_foreign_reservations() {
    assert_eq!(DeliveryState::default().cancel(1), Err(UnknownReservation));
    let reserved = DeliveryState::default().prepare(1, 4).expect("range can be reserved");
    assert_eq!(reserved.cancel(2), Err(UnknownReservation));
}
