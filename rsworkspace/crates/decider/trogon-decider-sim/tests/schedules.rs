//! Integration tests against the scheduler schedules WASM bundle.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::OnceLock;

use buffa::Message as _;
use buffa::MessageField;
use buffa::MessageName as _;
use trogon_decider_sim::{
    ScenarioError, ScenarioIr, ScenarioStep, SimError, SimFixture, SimHost, SimScenario, StepExpectation, StepOutcome,
    StreamIdResolution, WasmEngineConfig, WireEnvelope, assert_zero_imports,
};
use trogon_decider_wit::host::{self, CommandEnvelope};
use trogonai_base_proto::trogon::content::v1alpha1 as content_v1alpha1;
use trogonai_scheduler_proto::{CREATE_SCHEDULE_TYPE_URL, PAUSE_SCHEDULE_TYPE_URL, RESUME_SCHEDULE_TYPE_URL, v1};

const BACKUP_SCHEDULE_ID: &str = "sch_0198be07-a384-79e1-a376-f250f9181be9";
const BACKUP_STREAM_ID: &str = "0198be07a38479e1a376f250f9181be9";
const MISSING_SCHEDULE_ID: &str = "sch_0198be07-a384-79e1-a376-f250f9181bea";
const OTHER_SCHEDULE_ID: &str = "sch_0198be07-a384-79e1-a376-f250f9181beb";

fn schedules_wasm() -> Vec<u8> {
    SimFixture::schedules().bytes().to_vec()
}

/// The fixture compiled once for the whole test process on the default budget.
///
/// Compiling the component costs more than everything else a test here does,
/// and Cranelift runs unoptimized in debug and coverage builds, so compiling it
/// per test pushed this binary toward its timeout. Tests share the host the way
/// production shares one engine per process; every instantiation still gets
/// its own store and guest instance. A test that needs a different budget loads
/// its own host with `SimHost::load_with_config`.
fn schedules_host() -> &'static SimHost {
    static HOST: OnceLock<SimHost> = OnceLock::new();
    HOST.get_or_init(|| SimHost::load(&schedules_wasm()).expect("schedules component loads"))
}

fn create_command(id: &str) -> CommandEnvelope {
    create_command_with_data(id, br#"{"kind":"heartbeat"}"#.to_vec())
}

fn oversized_create_command(id: &str) -> CommandEnvelope {
    create_command_with_data(id, vec![0u8; 1_000_000])
}

fn create_command_with_data(id: &str, data: Vec<u8>) -> CommandEnvelope {
    CommandEnvelope {
        type_: CREATE_SCHEDULE_TYPE_URL.to_string(),
        payload: v1::CreateSchedule {
            schedule_id: id.to_string(),
            status: MessageField::some(v1::ScheduleStatus {
                kind: Some(v1::schedule_status::Scheduled {}.into()),
            }),
            schedule: MessageField::some(v1::Schedule {
                catchup_window: Default::default(),
                kind: Some(
                    v1::schedule::Every {
                        every: MessageField::some(buffa_types::google::protobuf::Duration {
                            seconds: 30,
                            nanos: 0,
                            ..buffa_types::google::protobuf::Duration::default()
                        }),
                        starts_at: MessageField::none(),
                    }
                    .into(),
                ),
            }),
            delivery: MessageField::some(v1::Delivery {
                kind: Some(
                    v1::delivery::NatsMessage {
                        subject: "agent.run".to_string(),
                        ttl: MessageField::none(),
                        source: MessageField::none(),
                    }
                    .into(),
                ),
            }),
            message: MessageField::some(v1::Message {
                content: MessageField::some(content_v1alpha1::Content {
                    content_type: "application/json".to_string(),
                    data,
                }),
                headers: Vec::new(),
            }),
        }
        .encode_to_vec(),
    }
}

fn schedule_created_event(id: &str) -> host::AnyEnvelope {
    let _ = create_command(id);
    host::AnyEnvelope {
        type_: v1::ScheduleCreated::FULL_NAME.to_string(),
        payload: v1::ScheduleCreated {
            schedule_id: id.to_string(),
            status: MessageField::some(v1::ScheduleStatus {
                kind: Some(v1::schedule_status::Scheduled {}.into()),
            }),
            schedule: MessageField::some(v1::Schedule {
                catchup_window: Default::default(),
                kind: Some(
                    v1::schedule::Every {
                        every: MessageField::some(buffa_types::google::protobuf::Duration {
                            seconds: 30,
                            nanos: 0,
                            ..buffa_types::google::protobuf::Duration::default()
                        }),
                        starts_at: MessageField::none(),
                    }
                    .into(),
                ),
            }),
            delivery: MessageField::some(v1::Delivery {
                kind: Some(
                    v1::delivery::NatsMessage {
                        subject: "agent.run".to_string(),
                        ttl: MessageField::none(),
                        source: MessageField::none(),
                    }
                    .into(),
                ),
            }),
            message: MessageField::some(v1::Message {
                content: MessageField::some(content_v1alpha1::Content {
                    content_type: "application/json".to_string(),
                    data: br#"{"kind":"heartbeat"}"#.to_vec(),
                }),
                headers: Vec::new(),
            }),
        }
        .encode_to_vec(),
    }
}

fn pause_command(id: &str) -> CommandEnvelope {
    CommandEnvelope {
        type_: PAUSE_SCHEDULE_TYPE_URL.to_string(),
        payload: v1::PauseSchedule {
            schedule_id: id.to_string(),
        }
        .encode_to_vec(),
    }
}

fn resume_command(id: &str) -> CommandEnvelope {
    CommandEnvelope {
        type_: RESUME_SCHEDULE_TYPE_URL.to_string(),
        payload: v1::ResumeSchedule {
            schedule_id: id.to_string(),
        }
        .encode_to_vec(),
    }
}

fn schedule_paused_event(id: &str) -> host::AnyEnvelope {
    host::AnyEnvelope {
        type_: v1::SchedulePaused::FULL_NAME.to_string(),
        payload: v1::SchedulePaused {
            schedule_id: id.to_string(),
        }
        .encode_to_vec(),
    }
}

fn schedule_resumed_event(id: &str) -> host::AnyEnvelope {
    host::AnyEnvelope {
        type_: v1::ScheduleResumed::FULL_NAME.to_string(),
        payload: v1::ScheduleResumed {
            schedule_id: id.to_string(),
        }
        .encode_to_vec(),
    }
}

fn unknown_command() -> CommandEnvelope {
    CommandEnvelope {
        type_: "type.googleapis.com/trogonai.scheduler.schedules.v1.DoesNotExist".to_string(),
        payload: Vec::new(),
    }
}

#[test]
fn schedules_fixture_has_no_external_imports() {
    assert_zero_imports(&schedules_wasm()).expect("schedules decider must have zero world imports");
}

#[test]
fn descriptor_lists_create_command() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let descriptor = instance.descriptor().unwrap();
    assert_eq!(descriptor.name, "scheduler.schedules");
    assert!(
        descriptor
            .commands
            .iter()
            .any(|spec| spec.command_type == CREATE_SCHEDULE_TYPE_URL)
    );
}

#[test]
fn stream_id_returns_the_key_the_schedule_is_stored_under() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let stream = instance
        .stream_id(&create_command(BACKUP_SCHEDULE_ID))
        .unwrap()
        .unwrap();
    assert_eq!(stream, BACKUP_STREAM_ID);
}

#[test]
fn run_wasm_resolves_the_first_steps_stream_id() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let mut scenario = ScenarioIr::new("resolve stream id");
    scenario.steps.push(ScenarioStep {
        when: WireEnvelope::from(create_command(BACKUP_SCHEDULE_ID)),
        expect: StepExpectation::Accepted,
    });

    let run = scenario.run_wasm(&mut instance).unwrap();
    assert_eq!(
        run.stream_id,
        Some(StreamIdResolution::Resolved(BACKUP_STREAM_ID.to_string()))
    );
}

#[test]
fn run_wasm_reports_no_stream_id_for_an_empty_scenario() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let scenario = ScenarioIr::new("no steps");
    let run = scenario.run_wasm(&mut instance).unwrap();
    assert!(run.stream_id.is_none());
}

#[test]
fn sim_host_applies_the_production_engine_config_by_default() {
    let host = schedules_host();
    assert_eq!(host.config(), WasmEngineConfig::default());
}

#[test]
fn a_runaway_decider_traps_on_fuel_exhaustion_like_production_would() {
    let config = WasmEngineConfig::default().with_fuel_per_call(1);
    let host = SimHost::load_with_config(&schedules_wasm(), config).unwrap();

    // Every guest call is armed with this same starved fuel budget (mirroring
    // production's `arm_guest_call`), so either instantiation or the first
    // guest export call must trap with `OutOfFuel`, not run unbounded.
    let trap = match host.instantiate(()) {
        Err(SimError::Instantiate { source }) => source,
        Err(other) => panic!("expected SimError::Instantiate on fuel exhaustion, got {other}"),
        Ok(mut instance) => match instance.descriptor() {
            Err(source) => source,
            Ok(descriptor) => panic!("expected a fuel-exhaustion trap, but the guest call succeeded: {descriptor:?}"),
        },
    };
    assert!(
        matches!(trap.downcast_ref::<wasmtime::Trap>(), Some(wasmtime::Trap::OutOfFuel)),
        "expected an OutOfFuel trap, got {trap}"
    );
}

#[test]
fn a_runaway_decider_traps_on_an_expired_epoch_deadline_like_production_would() {
    let config = WasmEngineConfig::default().with_epoch_ticks_per_call(0);
    let host = SimHost::load_with_config(&schedules_wasm(), config).unwrap();

    // A zero-tick deadline is already expired before the first guest call arms it, so either
    // instantiation or the first guest export call must trap with `Interrupt`, not run unbounded.
    let trap = match host.instantiate(()) {
        Err(SimError::Instantiate { source }) => source,
        Err(other) => panic!("expected SimError::Instantiate on epoch expiry, got {other}"),
        Ok(mut instance) => match instance.descriptor() {
            Err(source) => source,
            Ok(descriptor) => panic!("expected an epoch-expiry trap, but the guest call succeeded: {descriptor:?}"),
        },
    };
    assert!(
        matches!(trap.downcast_ref::<wasmtime::Trap>(), Some(wasmtime::Trap::Interrupt)),
        "expected an Interrupt trap, got {trap}"
    );
}

#[test]
fn a_runaway_decider_traps_on_a_memory_ceiling_like_production_would() {
    let config = WasmEngineConfig::default().with_max_memory_bytes(2 * 1024 * 1024);
    let host = SimHost::load_with_config(&schedules_wasm(), config).unwrap();
    let mut instance = host.instantiate(()).unwrap();

    // A payload this large forces the guest to grow its linear memory past the starved ceiling
    // mid-`decide`, matching how production would trap a session that outgrows its budget.
    SimScenario::new()
        .when(oversized_create_command(BACKUP_SCHEDULE_ID))
        .then_trap()
        .run(&mut instance)
        .unwrap();
}

#[test]
fn then_accepted_passes_for_create() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_accepted()
        .run(&mut instance)
        .unwrap();
}

#[test]
fn then_accepted_reports_rejection_mismatch() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(pause_command(MISSING_SCHEDULE_ID))
        .then_accepted()
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::AcceptanceGotRejection { .. }),
        "{error}"
    );
}

#[test]
fn then_accepted_reports_fault_mismatch() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(unknown_command())
        .then_accepted()
        .run(&mut instance)
        .unwrap_err();
    assert!(matches!(&error, ScenarioError::AcceptanceGotFault { .. }), "{error}");
}

#[test]
fn then_error_matches_fault_code() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::new()
        .when(unknown_command())
        .then_error("invalid-command")
        .run(&mut instance)
        .unwrap();
}

#[test]
fn then_error_matches_rejection() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::new()
        .when(pause_command(MISSING_SCHEDULE_ID))
        .then_error("rejected")
        .run(&mut instance)
        .unwrap();
}

#[test]
fn then_error_reports_rejection_mismatch() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(pause_command(MISSING_SCHEDULE_ID))
        .then_error("some-other-code")
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::ErrorGotRejection { error, .. } if error.code() == "rejected"),
        "{error}"
    );
}

#[test]
fn then_error_reports_fault_mismatch() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(unknown_command())
        .then_error("some-other-code")
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::ErrorGotFault { error, .. } if error.code() == "invalid-command"),
        "{error}"
    );
}

#[test]
fn then_error_reports_unexpected_events() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_error("rejected")
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::ErrorGotEvents { count: 1, .. }),
        "{error}"
    );
}

#[test]
fn then_rejected_passes_for_missing_pause() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::new()
        .when(pause_command(MISSING_SCHEDULE_ID))
        .then_rejected()
        .run(&mut instance)
        .unwrap();
}

#[test]
fn then_rejected_reports_event_count() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_rejected()
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::RejectionGotEvents { count: 1 }),
        "{error}"
    );
}

#[test]
fn then_rejected_reports_fault_mismatch() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(unknown_command())
        .then_rejected()
        .run(&mut instance)
        .unwrap_err();
    assert!(matches!(&error, ScenarioError::RejectionGotFault { .. }), "{error}");
}

#[test]
fn then_events_reports_count_mismatch() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_events([])
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::EventCountMismatch { expected: 0, actual: 1 }),
        "{error}"
    );
}

#[test]
fn then_events_reports_payload_mismatch() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_events([schedule_created_event(OTHER_SCHEDULE_ID)])
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::EventMismatch { index: 0, .. }),
        "{error}"
    );
}

#[test]
fn then_events_reports_fault() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(unknown_command())
        .then_events([schedule_created_event(BACKUP_SCHEDULE_ID)])
        .run(&mut instance)
        .unwrap_err();
    assert!(
        matches!(&error, ScenarioError::EventsGotFault { error, .. } if error.code() == "invalid-command"),
        "{error}"
    );
}

#[test]
fn run_requires_a_command() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new().run(&mut instance).unwrap_err();
    assert!(matches!(&error, ScenarioError::MissingWhen), "{error}");
}

#[test]
fn run_requires_a_then_expectation() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .run(&mut instance)
        .unwrap_err();
    assert!(matches!(&error, ScenarioError::MissingExpectation), "{error}");
}

#[test]
fn then_events_reports_rejection() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(pause_command(MISSING_SCHEDULE_ID))
        .then_events([schedule_created_event(BACKUP_SCHEDULE_ID)])
        .run(&mut instance)
        .unwrap_err();
    assert!(matches!(&error, ScenarioError::EventsGotRejection { .. }), "{error}");
}

#[test]
fn then_trap_reports_events_mismatch_when_no_trap_occurs() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_trap()
        .run(&mut instance)
        .unwrap_err();
    assert!(matches!(&error, ScenarioError::TrapGotEvents { count: 1 }), "{error}");
}

#[test]
fn default_scenario_matches_new() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::default()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_accepted()
        .run(&mut instance)
        .unwrap();
}

#[test]
fn create_schedule_from_initial_state() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_events([schedule_created_event(BACKUP_SCHEDULE_ID)])
        .run(&mut instance)
        .unwrap();
}

#[test]
fn pause_existing_schedule() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::new()
        .given([schedule_created_event(BACKUP_SCHEDULE_ID)])
        .when(CommandEnvelope {
            type_: PAUSE_SCHEDULE_TYPE_URL.to_string(),
            payload: v1::PauseSchedule {
                schedule_id: BACKUP_SCHEDULE_ID.to_string(),
            }
            .encode_to_vec(),
        })
        .then_events([host::AnyEnvelope {
            type_: v1::SchedulePaused::FULL_NAME.to_string(),
            payload: v1::SchedulePaused {
                schedule_id: BACKUP_SCHEDULE_ID.to_string(),
            }
            .encode_to_vec(),
        }])
        .run(&mut instance)
        .unwrap();
}

#[test]
fn evolve_skips_events_outside_this_deciders_set() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    // An envelope outside the schedules event set must be skipped without affecting state
    // (matching the native runtime replay), so a fresh create still succeeds afterward.
    let foreign = host::AnyEnvelope {
        type_: "trogonai.scheduler.schedules.v1.NotAnEvent".to_string(),
        payload: vec![1, 2, 3],
    };
    SimScenario::new()
        .given([foreign])
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_events([schedule_created_event(BACKUP_SCHEDULE_ID)])
        .run(&mut instance)
        .unwrap();
}

#[test]
fn successful_decisions_advance_the_same_session() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_events([schedule_created_event(BACKUP_SCHEDULE_ID)])
        .when(pause_command(BACKUP_SCHEDULE_ID))
        .then_events([schedule_paused_event(BACKUP_SCHEDULE_ID)])
        .when(resume_command(BACKUP_SCHEDULE_ID))
        .then_events([schedule_resumed_event(BACKUP_SCHEDULE_ID)])
        .run(&mut instance)
        .unwrap();
}

#[test]
fn both_wasm_runners_restore_accepted_history_after_rejection_and_fault() {
    let mut scenario = ScenarioIr::new("resume after a rejected pause and a malformed command");
    scenario.given.push(schedule_created_event(BACKUP_SCHEDULE_ID).into());
    for (command, expect) in [
        (pause_command(BACKUP_SCHEDULE_ID), StepExpectation::Accepted),
        (pause_command(BACKUP_SCHEDULE_ID), StepExpectation::Rejected),
        (unknown_command(), StepExpectation::Error("invalid-command".into())),
        (
            resume_command(BACKUP_SCHEDULE_ID),
            StepExpectation::Events(vec![schedule_resumed_event(BACKUP_SCHEDULE_ID).into()]),
        ),
    ] {
        scenario.steps.push(ScenarioStep {
            when: command.into(),
            expect,
        });
    }

    let host = schedules_host();
    scenario
        .to_sim_scenario()
        .run(&mut host.instantiate(()).unwrap())
        .unwrap();
    let run = scenario.run_wasm(&mut host.instantiate(()).unwrap()).unwrap();
    assert!(matches!(run.steps[1], StepOutcome::Rejected(_)));
    assert!(matches!(&run.steps[2], StepOutcome::Faulted(error) if error.code == "invalid-command"));
    assert_eq!(
        run.steps[3],
        StepOutcome::Events(vec![schedule_resumed_event(BACKUP_SCHEDULE_ID).into()])
    );
}

#[test]
fn multi_step_scenario_reports_which_step_failed() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    let error = SimScenario::new()
        .when(create_command(BACKUP_SCHEDULE_ID))
        .then_events([schedule_created_event(BACKUP_SCHEDULE_ID)])
        .when(pause_command(BACKUP_SCHEDULE_ID))
        .then_rejected()
        .run(&mut instance)
        .unwrap_err();
    match &error {
        ScenarioError::Step { index, source } => {
            assert_eq!(*index, 1);
            assert!(matches!(
                source.as_ref(),
                ScenarioError::RejectionGotEvents { count: 1 }
            ));
        }
        other => panic!("expected ScenarioError::Step, got {other}"),
    }
}

#[test]
fn snapshot_round_trips_into_a_restored_session() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();

    // A successful decision must already be reflected in the snapshot.
    let snapshot = {
        let mut session = instance.open_session(None).unwrap().unwrap();
        session.decide(&create_command(BACKUP_SCHEDULE_ID)).unwrap().unwrap();
        session.snapshot().unwrap()
    };
    assert!(snapshot.is_some(), "guest should produce a snapshot frame");

    // A fresh session restored from that snapshot must already see the schedule as present,
    // so re-creating it is rejected without replaying any events.
    let mut restored = instance.open_session(snapshot.as_deref()).unwrap().unwrap();
    let outcome = restored.decide(&create_command(BACKUP_SCHEDULE_ID)).unwrap();
    assert!(matches!(outcome, Err(host::DecideError::Rejected(_))), "{outcome:?}");
}

#[test]
fn invalid_snapshot_returns_a_guest_error_and_the_instance_can_open_a_fresh_session() {
    let host = schedules_host();
    let mut instance = host.instantiate(()).unwrap();
    assert!(matches!(
        instance.open_session(Some(&[])),
        Ok(Err(error)) if error.code == "snapshot-decode-failed" && !error.details.is_empty()
    ));
    let invalid = trogon_decider_guest_sdk::encode_snapshot(
        &trogonai_scheduler_proto::state_v1::State::default(),
        trogonai_scheduler_proto::SCHEDULES_STATE_SCHEMA_VERSION,
    );
    assert!(matches!(
        instance.open_session(Some(&invalid)),
        Ok(Err(error)) if error.code == "invalid-snapshot-state" && error.details[0].1 == "state value is missing"
    ));
    let mut session = instance.open_session(None).unwrap().unwrap();
    session.decide(&create_command(BACKUP_SCHEDULE_ID)).unwrap().unwrap();
}
