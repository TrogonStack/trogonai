use trogon_decider::Evolve;
use trogon_decider_testing::TestCase;
use trogonai_board_coordination_proto::gateway_ingress::{GatewayBindingEventCase, GatewayIngressEventCase};

use super::*;

fn integration() -> GatewayIntegration {
    GatewayIntegration::new("slack", "support").unwrap()
}

fn slack_location() -> ProviderLocation {
    ProviderLocation::slack_channel("T01", "C01").unwrap()
}

fn github_location() -> ProviderLocation {
    ProviderLocation::github_repository(42).unwrap()
}

fn bound(location: &ProviderLocation, board_id: &str) -> GatewayBindingEvent {
    GatewayBindingEvent {
        event: Some(GatewayBindingEventCase::LocationBound(Box::new(
            v1::GatewayLocationBound {
                integration: v1::ProviderIntegration::from(&integration()).into(),
                location: v1::ProviderLocation::from(location).into(),
                board_id: board_id.to_owned(),
            },
        ))),
    }
}

fn unbound(location: &ProviderLocation, board_id: &str) -> GatewayBindingEvent {
    GatewayBindingEvent {
        event: Some(GatewayBindingEventCase::LocationUnbound(Box::new(
            v1::GatewayLocationUnbound {
                integration: v1::ProviderIntegration::from(&integration()).into(),
                location: v1::ProviderLocation::from(location).into(),
                board_id: board_id.to_owned(),
            },
        ))),
    }
}

#[test]
fn integration_and_location_validate_provider_values() {
    assert!(GatewayIntegration::new("slack", "support").is_ok());
    assert!(GatewayIntegration::new("slack", "bad.id").is_err());
    assert!(GatewayIntegration::new("", "support").is_err());
    assert!(ProviderLocation::slack_channel("T01", "C01").is_ok());
    assert!(ProviderLocation::slack_channel("", "C01").is_err());
    assert!(ProviderLocation::github_repository(42).is_ok());
    assert!(ProviderLocation::github_repository(0).is_err());
}

#[test]
fn stream_ids_are_stable_and_separate_integrations_and_locations() {
    let integration = integration();
    let other_integration = GatewayIntegration::new("github", "support").unwrap();
    let first = gateway_binding_stream_id(&integration, &slack_location());

    assert_eq!(first, gateway_binding_stream_id(&integration, &slack_location()));
    assert!(valid_binding_stream_id(&first));
    assert_ne!(first, gateway_binding_stream_id(&integration, &github_location()));
    assert_ne!(first, gateway_binding_stream_id(&other_integration, &slack_location()));
    assert_ne!(first, gateway_poison_stream_id(&integration));
}

#[test]
fn binding_decide_binds_once_unbinds_and_rebinds() {
    let location = slack_location();
    let bind = || BindGatewayLocation::new(integration(), location.clone(), "brd_one").unwrap();

    let first = TestCase::new()
        .given_no_history()
        .when(bind())
        .then([bound(&location, "brd_one")]);
    assert_eq!(
        first.resulting_state().binding().unwrap().unwrap().board_id(),
        "brd_one"
    );

    TestCase::new()
        .given([bound(&location, "brd_one")])
        .when(bind())
        .then_error(GatewayIngressError::AlreadyBound);

    let released = TestCase::new()
        .given([bound(&location, "brd_one")])
        .when(UnbindGatewayLocation::new(integration(), location.clone(), "brd_one").unwrap())
        .then([unbound(&location, "brd_one")]);
    assert!(released.resulting_state().binding().unwrap().is_none());

    let rebound = TestCase::new()
        .given([bound(&location, "brd_one"), unbound(&location, "brd_one")])
        .when(BindGatewayLocation::new(integration(), location.clone(), "brd_two").unwrap())
        .then([bound(&location, "brd_two")]);
    assert_eq!(
        rebound.resulting_state().binding().unwrap().unwrap().board_id(),
        "brd_two"
    );
}

#[test]
fn unbind_rejects_a_different_board() {
    let location = slack_location();

    TestCase::new()
        .given([bound(&location, "brd_one")])
        .when(UnbindGatewayLocation::new(integration(), location, "brd_two").unwrap())
        .then_error(GatewayIngressError::WrongBoard);
}

#[test]
fn binding_derives_its_stream_and_rejects_history_for_another_location() {
    let bind = BindGatewayLocation::new(integration(), slack_location(), "brd_one").unwrap();
    assert_eq!(
        bind.stream_id(),
        gateway_binding_stream_id(&integration(), &slack_location())
    );
    TestCase::new()
        .given([bound(&github_location(), "brd_one")])
        .when(bind)
        .then_error(GatewayIngressError::StreamMismatch);
}

#[test]
fn invalid_gateway_commands_fail_before_execution() {
    assert_eq!(
        BindGatewayLocation::new(integration(), slack_location(), " ").unwrap_err(),
        GatewayIngressError::InvalidBoard
    );
    assert_eq!(
        UnbindGatewayLocation::new(integration(), slack_location(), "").unwrap_err(),
        GatewayIngressError::InvalidBoard
    );
    for (id, retention) in [(" ", DEFAULT_GATEWAY_POISON_RETENTION), ("Ev01", Duration::ZERO)] {
        assert_eq!(
            RecordGatewayPoison::new(integration(), delivery(id), "malformed", 1_000, retention).unwrap_err(),
            GatewayIngressError::InvalidEvent
        );
    }
    assert_eq!(
        LocateGatewayPoison::new(integration(), "Ev01", 1_000, 0).unwrap_err(),
        GatewayIngressError::InvalidEvent
    );
}

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const RETENTION_MS: u64 = 30 * DAY_MS;

fn delivery(delivery_id: &str) -> GatewayPoisonDelivery {
    GatewayPoisonDelivery {
        delivery_id: delivery_id.into(),
        subject: "slack-support.event.message".into(),
        stream_sequence: 7,
        headers: vec![("Nats-Msg-Id".into(), delivery_id.into())],
        payload: b"{}".to_vec(),
    }
}

fn record_command(delivery_id: &str, recorded_at_ms: u64) -> RecordGatewayPoison {
    RecordGatewayPoison::new(
        integration(),
        delivery(delivery_id),
        "malformed payload",
        recorded_at_ms,
        DEFAULT_GATEWAY_POISON_RETENTION,
    )
    .unwrap()
}

fn ingress_event(event: GatewayIngressEventCase) -> GatewayIngressEvent {
    GatewayIngressEvent { event: Some(event) }
}

fn poison_recorded_event(command: &RecordGatewayPoison) -> GatewayIngressEvent {
    let payload_retained = command.delivery.payload.len() <= MAX_RETAINED_POISON_PAYLOAD_BYTES;
    ingress_event(GatewayIngressEventCase::PoisonRecorded(Box::new(
        v1::GatewayPoisonRecorded {
            integration: v1::ProviderIntegration::from(&command.integration).into(),
            delivery_id: command.delivery.delivery_id.clone(),
            subject: command.delivery.subject.clone(),
            reason: command.reason.clone(),
            payload_sha256: gateway_payload_sha256(&command.delivery.payload),
            recorded_at_ms: command.recorded_at_ms,
            expires_at_ms: command.recorded_at_ms + RETENTION_MS,
            stream_sequence: command.delivery.stream_sequence,
            headers: command
                .delivery
                .headers
                .iter()
                .map(|(name, value)| v1::GatewayDeliveryHeader {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect(),
            payload: if payload_retained {
                command.delivery.payload.clone()
            } else {
                Vec::new()
            },
            payload_retained,
        },
    )))
}

fn recorded(delivery_id: &str, recorded_at_ms: u64) -> GatewayIngressEvent {
    poison_recorded_event(&record_command(delivery_id, recorded_at_ms))
}

fn dismissed(delivery_id: &str, recorded_at_ms: u64, dismissed_at_ms: u64) -> GatewayIngressEvent {
    ingress_event(GatewayIngressEventCase::PoisonDismissed(Box::new(
        v1::GatewayPoisonDismissed {
            delivery_id: delivery_id.into(),
            dismissed_at_ms,
            recorded_at_ms,
        },
    )))
}

fn replayed(delivery_id: &str, recorded_at_ms: u64, attempt: u64, replayed_at_ms: u64) -> GatewayIngressEvent {
    ingress_event(GatewayIngressEventCase::PoisonReplayed(Box::new(
        v1::GatewayPoisonReplayed {
            delivery_id: delivery_id.into(),
            attempt,
            replayed_at_ms,
            recorded_at_ms,
        },
    )))
}

fn replay_failed(delivery_id: &str, recorded_at_ms: u64, attempt: u64, reason: &str) -> GatewayIngressEvent {
    ingress_event(GatewayIngressEventCase::PoisonReplayFailed(Box::new(
        v1::GatewayPoisonReplayFailed {
            delivery_id: delivery_id.into(),
            attempt,
            reason: reason.into(),
            recorded_at_ms,
        },
    )))
}

fn expired(delivery_id: &str) -> GatewayIngressEvent {
    ingress_event(GatewayIngressEventCase::PoisonExpired(Box::new(
        v1::GatewayPoisonExpired {
            delivery_id: delivery_id.into(),
        },
    )))
}

fn failed(reason: &str) -> GatewayPoisonReplayOutcome {
    GatewayPoisonReplayOutcome::Failed { reason: reason.into() }
}

#[test]
fn poison_records_once_per_delivery() {
    let record = record_command("Ev01", 1_000);
    let then = TestCase::<RecordGatewayPoison>::new()
        .given_no_history()
        .when(record.clone())
        .then([recorded("Ev01", 1_000)]);

    let Some(GatewayIngressEventCase::PoisonRecorded(event)) = &then.then_events()[0].event else {
        panic!("expected a poison record");
    };
    assert_eq!(event.expires_at_ms, 1_000 + RETENTION_MS);
    assert_eq!(event.payload, b"{}");
    assert!(event.payload_retained);
    assert_eq!(event.headers.len(), 1);
    assert!(then.resulting_state().is_recorded("Ev01"));

    TestCase::<RecordGatewayPoison>::new()
        .given(then.history())
        .when(record)
        .then_error(GatewayIngressError::AlreadyRecorded);
}

#[test]
fn poison_keeps_only_the_stream_sequence_for_an_oversized_body() {
    let mut command = record_command("Ev01", 1_000);
    command.delivery.payload = vec![b'a'; MAX_RETAINED_POISON_PAYLOAD_BYTES + 1];
    let then = TestCase::<RecordGatewayPoison>::new()
        .given_no_history()
        .when(command.clone())
        .then([poison_recorded_event(&command)]);
    let record = then.resulting_state().record("Ev01").unwrap();

    assert!(!record.payload_retained);
    assert_eq!(record.stream_sequence, 7);
    assert!(poison_record_replayable(record));
}

#[test]
fn dismiss_resolves_an_open_record_once() {
    let dismiss = DismissGatewayPoison::new(integration(), "Ev01", 1_000, 2_000);
    let then = TestCase::<DismissGatewayPoison>::new()
        .given([recorded("Ev01", 1_000)])
        .when(dismiss.clone())
        .then([dismissed("Ev01", 1_000, 2_000)]);
    let record = then.resulting_state().record("Ev01").unwrap();

    assert!(poison_record_resolved(record));
    assert_eq!(record.resolved_at_ms, 2_000);
    TestCase::<DismissGatewayPoison>::new()
        .given(then.history())
        .when(dismiss)
        .then_error(GatewayIngressError::AlreadyResolved);
    TestCase::<DismissGatewayPoison>::new()
        .given([recorded("Ev01", 1_000)])
        .when(DismissGatewayPoison::new(integration(), "Ev02", 1_000, 2_000))
        .then_error(GatewayIngressError::NotRecorded);
}

#[test]
fn a_failed_replay_keeps_the_record_open_with_the_new_failure() {
    let failure = ReplayGatewayPoison::new(integration(), "Ev01", 1_000, 1, failed("board is gone"), 2_000);
    let then = TestCase::<ReplayGatewayPoison>::new()
        .given([recorded("Ev01", 1_000)])
        .when(failure.clone())
        .then([replay_failed("Ev01", 1_000, 1, "board is gone")]);
    let record = then.resulting_state().record("Ev01").unwrap();

    assert!(!poison_record_resolved(record));
    assert_eq!(record.replay_attempts, 1);
    assert_eq!(record.reason, "board is gone");
    TestCase::<ReplayGatewayPoison>::new()
        .given(then.history())
        .when(failure)
        .then_error(GatewayIngressError::ReplayAttemptConflict);

    let then = TestCase::<ReplayGatewayPoison>::new()
        .given(then.history())
        .when(ReplayGatewayPoison::new(
            integration(),
            "Ev01",
            1_000,
            2,
            GatewayPoisonReplayOutcome::Succeeded,
            3_000,
        ))
        .then([replayed("Ev01", 1_000, 2, 3_000)]);
    let record = then.resulting_state().record("Ev01").unwrap();
    assert_eq!(
        record.resolution.as_known(),
        Some(state_v1::GatewayPoisonResolution::GATEWAY_POISON_RESOLUTION_REPLAYED)
    );
    assert_eq!(record.resolved_at_ms, 3_000);
}

#[test]
fn a_record_without_a_kept_delivery_cannot_be_replayed() {
    let mut command = record_command("Ev01", 1_000);
    command.delivery.payload = vec![b'a'; MAX_RETAINED_POISON_PAYLOAD_BYTES + 1];
    command.delivery.stream_sequence = 0;

    TestCase::<ReplayGatewayPoison>::new()
        .given([poison_recorded_event(&command)])
        .when(ReplayGatewayPoison::new(
            integration(),
            "Ev01",
            1_000,
            1,
            GatewayPoisonReplayOutcome::Succeeded,
            2_000,
        ))
        .then_error(GatewayIngressError::NotReplayable);
}

#[test]
fn expired_records_stop_being_listed_and_are_pruned() {
    let history = [recorded("Ev01", 1_000), recorded("Ev02", 20 * DAY_MS)];
    let now = 1_000 + RETENTION_MS;

    TestCase::<DismissGatewayPoison>::new()
        .given(history.clone())
        .when(DismissGatewayPoison::new(integration(), "Ev01", 1_000, now))
        .then_error(GatewayIngressError::Expired);

    let then = TestCase::<ExpireGatewayPoison>::new()
        .given(history)
        .when(ExpireGatewayPoison::new(integration(), now))
        .then([expired("Ev01")]);
    let state = then.resulting_state();
    assert!(!state.is_recorded("Ev01"));
    assert!(state.is_recorded("Ev02"));

    TestCase::<ExpireGatewayPoison>::new()
        .given(then.history())
        .when(ExpireGatewayPoison::new(integration(), now))
        .then_error(GatewayIngressError::NothingExpired);
}

#[test]
fn listing_leaves_out_expired_records() {
    let state = [recorded("Ev01", 1_000), recorded("Ev02", 20 * DAY_MS)]
        .iter()
        .try_fold(GatewayIngressState::default(), |state, event| state.evolve(event))
        .unwrap();

    let listed: Vec<_> = state
        .retained_records(1_000 + RETENTION_MS)
        .map(|record| record.delivery_id.as_str())
        .collect();
    assert_eq!(listed, ["Ev02"]);
}

#[test]
fn recording_prunes_expired_records_and_can_record_an_expired_delivery_again() {
    let later = 2_000 + RETENTION_MS;
    let then = TestCase::<RecordGatewayPoison>::new()
        .given([recorded("Ev01", 1_000)])
        .when(record_command("Ev01", later))
        .then([expired("Ev01"), recorded("Ev01", later)]);
    let state = then.resulting_state();

    assert_eq!(state.records().len(), 1);
    assert_eq!(state.record("Ev01").unwrap().recorded_at_ms, later);
}

#[test]
fn records_without_an_expiry_are_kept() {
    let mut snapshot = state_v1::GatewayIngressStateSnapshot::from(
        GatewayIngressState::default().evolve(&recorded("Ev01", 1_000)).unwrap(),
    );
    snapshot.poison_records[0].expires_at_ms = 0;
    let state = GatewayIngressState::try_from(snapshot).unwrap();

    assert_eq!(state.retained_records(u64::MAX).count(), 1);
    assert!(
        state
            .expired_delivery_ids(u64::MAX, None, MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION)
            .is_empty()
    );
}

fn located(delivery_id: &str, recorded_at_ms: u64, event_sequence: u64) -> GatewayIngressEvent {
    ingress_event(GatewayIngressEventCase::PoisonLocated(Box::new(
        v1::GatewayPoisonLocated {
            delivery_id: delivery_id.into(),
            recorded_at_ms,
            event_sequence,
        },
    )))
}

/// More expired records than one decision may prune, the oldest first.
fn expired_backlog() -> (Vec<GatewayIngressEvent>, Vec<String>) {
    let ids: Vec<String> = (0..MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION + 3)
        .map(|index| format!("Old{index:04}"))
        .collect();
    let history = ids.iter().map(|id| recorded(id, 1_000)).collect();
    (history, ids)
}

#[test]
fn a_sweep_prunes_a_large_backlog_over_several_decisions() {
    let (history, ids) = expired_backlog();
    let now = 1_000 + RETENTION_MS;
    let first = TestCase::<ExpireGatewayPoison>::new()
        .given(history)
        .when(ExpireGatewayPoison::new(integration(), now))
        .then(
            ids[..MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION]
                .iter()
                .map(|id| expired(id))
                .collect::<Vec<_>>(),
        );
    assert_eq!(first.resulting_state().records().len(), 3);

    let second = TestCase::<ExpireGatewayPoison>::new()
        .given(first.history())
        .when(ExpireGatewayPoison::new(integration(), now))
        .then(
            ids[MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION..]
                .iter()
                .map(|id| expired(id))
                .collect::<Vec<_>>(),
        );
    assert!(second.resulting_state().records().is_empty());
}

#[test]
fn an_action_on_a_large_backlog_prunes_only_a_capped_batch() {
    let (mut history, ids) = expired_backlog();
    history.push(recorded("Ev01", 20 * DAY_MS));
    let now = 1_000 + RETENTION_MS;

    let then = TestCase::<DismissGatewayPoison>::new()
        .given(history)
        .when(DismissGatewayPoison::new(integration(), "Ev01", 20 * DAY_MS, now))
        .then(
            ids[..MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION]
                .iter()
                .map(|id| expired(id))
                .chain([dismissed("Ev01", 20 * DAY_MS, now)])
                .collect::<Vec<_>>(),
        );
    assert_eq!(then.then_events().len(), MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION + 1);
}

#[test]
fn recording_a_delivery_again_prunes_its_own_expired_record_past_the_cap() {
    let (mut history, ids) = expired_backlog();
    history.push(recorded("Ev01", 1_000));
    let later = 2_000 + RETENTION_MS;

    let then = TestCase::<RecordGatewayPoison>::new()
        .given(history)
        .when(record_command("Ev01", later))
        .then(
            std::iter::once(expired("Ev01"))
                .chain(
                    ids[..MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION - 1]
                        .iter()
                        .map(|id| expired(id)),
                )
                .chain([recorded("Ev01", later)])
                .collect::<Vec<_>>(),
        );
    assert_eq!(then.then_events().len(), MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION + 1);
    assert_eq!(then.resulting_state().record("Ev01").unwrap().recorded_at_ms, later);
}

#[test]
fn locating_notes_the_recording_event_position_once() {
    let locate = LocateGatewayPoison::new(integration(), "Ev01", 1_000, 42).unwrap();
    let then = TestCase::<LocateGatewayPoison>::new()
        .given([recorded("Ev01", 1_000)])
        .when(locate.clone())
        .then([located("Ev01", 1_000, 42)]);
    assert_eq!(
        then.resulting_state().record("Ev01").unwrap().recorded_event_sequence,
        42
    );

    TestCase::<LocateGatewayPoison>::new()
        .given(then.history())
        .when(locate)
        .then_error(GatewayIngressError::AlreadyLocated);
}

#[test]
fn locating_an_earlier_record_of_a_delivery_is_refused() {
    let later = 2_000 + RETENTION_MS;
    TestCase::<LocateGatewayPoison>::new()
        .given([recorded("Ev01", 1_000), expired("Ev01"), recorded("Ev01", later)])
        .when(LocateGatewayPoison::new(integration(), "Ev01", 1_000, 42).unwrap())
        .then_error(GatewayIngressError::NotRecorded);
}

#[test]
fn dismiss_and_replay_refuse_an_earlier_record_of_the_delivery() {
    let later = 2_000 + RETENTION_MS;
    let history = [recorded("Ev01", 1_000), expired("Ev01"), recorded("Ev01", later)];

    TestCase::<DismissGatewayPoison>::new()
        .given(history.clone())
        .when(DismissGatewayPoison::new(integration(), "Ev01", 1_000, later + 1))
        .then_error(GatewayIngressError::NotRecorded);
    TestCase::<ReplayGatewayPoison>::new()
        .given(history.clone())
        .when(ReplayGatewayPoison::new(
            integration(),
            "Ev01",
            1_000,
            1,
            GatewayPoisonReplayOutcome::Succeeded,
            later + 1,
        ))
        .then_error(GatewayIngressError::NotRecorded);
    TestCase::<DismissGatewayPoison>::new()
        .given(history)
        .when(DismissGatewayPoison::new(integration(), "Ev01", later, later + 1))
        .then([dismissed("Ev01", later, later + 1)]);
}

#[test]
fn an_action_event_for_another_record_does_not_apply() {
    let state = GatewayIngressState::default().evolve(&recorded("Ev01", 1_000)).unwrap();

    assert_eq!(
        state.clone().evolve(&dismissed("Ev01", 999, 2_000)).unwrap_err(),
        GatewayIngressError::InvalidEvent
    );
    assert_eq!(
        state.clone().evolve(&replayed("Ev01", 999, 1, 2_000)).unwrap_err(),
        GatewayIngressError::InvalidEvent
    );
    assert_eq!(
        state
            .clone()
            .evolve(&replay_failed("Ev01", 999, 1, "again"))
            .unwrap_err(),
        GatewayIngressError::InvalidEvent
    );
    // Events written before actions named their record still apply.
    let resolved = state.evolve(&dismissed("Ev01", 0, 2_000)).unwrap();
    assert!(poison_record_resolved(resolved.record("Ev01").unwrap()));
}

#[test]
fn gateway_snapshot_and_replay_preserve_released_location_identity() {
    let location = slack_location();
    let released = GatewayBindingState::default()
        .evolve(&bound(&location, "one"))
        .unwrap()
        .evolve(&unbound(&location, "one"))
        .unwrap();
    let bytes = released.encode().unwrap();
    let restored = GatewayBindingState::decode(SnapshotPayloadData::new(&bytes)).unwrap();
    assert_eq!(restored, released);
    assert_eq!(
        restored.evolve(&bound(&github_location(), "two")),
        Err(GatewayIngressError::StreamMismatch)
    );
}

#[test]
fn incomplete_gateway_snapshots_fail_during_decode() {
    let binding = state_v1::GatewayBindingStateSnapshot {
        board_id: "board".into(),
        ..Default::default()
    };
    let bytes = SnapshotPayloadEncode::encode(&binding).unwrap();
    assert!(matches!(
        GatewayBindingState::decode(SnapshotPayloadData::new(&bytes)),
        Err(GatewaySnapshotDecodeError::Domain(GatewayIngressError::InvalidEvent))
    ));
    let mut ingress = state_v1::GatewayIngressStateSnapshot::from(
        GatewayIngressState::default().evolve(&recorded("Ev01", 1_000)).unwrap(),
    );
    ingress.integration = Default::default();
    let bytes = SnapshotPayloadEncode::encode(&ingress).unwrap();
    assert!(matches!(
        GatewayIngressState::decode(SnapshotPayloadData::new(&bytes)),
        Err(GatewaySnapshotDecodeError::Domain(GatewayIngressError::InvalidEvent))
    ));
}
