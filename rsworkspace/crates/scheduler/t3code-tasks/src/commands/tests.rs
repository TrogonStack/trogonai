use std::collections::BTreeSet;
use std::time::Duration;

use buffa::MessageField;
use trogon_decider::Evolve;
use trogon_decider_runtime::CommandPrincipal;
use trogon_decider_testing::TestCase;
use trogon_identity_types::SubjectPrincipal;
use trogon_scheduler::ScheduleOwner;
use trogonai_t3code_tasks_proto::{TaskEventCase, TaskRunStartedSource, TimerStatusKind, v1alpha1};

use super::domain::*;
use super::state::{EvolveError, TaskStateView};
use super::*;

const TASK: &str = "tsk_0b84cdde-fedb-579c-8851-72e59ce00dab";
const TASK_KEY: &str = "scheduled-task:one";
const RUN_1: &str = "run_0190b6a0-0000-7000-8000-000000000001";
const RUN_2: &str = "run_0190b6a0-0000-7000-8000-000000000002";
const RUN_3: &str = "run_0190b6a0-0000-7000-8000-000000000003";

fn owner(id: &str) -> CommandPrincipal {
    let principal = SubjectPrincipal::from_tokens("service", id).unwrap();
    CommandPrincipal::new(principal.kind(), principal.principal_id())
}

fn key() -> TaskStreamId {
    TaskStreamId::new(owner("alice"), TaskId::parse(TASK).unwrap())
}

fn instant(seconds: i64) -> Instant {
    Instant::new(seconds, 0).unwrap()
}

fn interval(seconds: u64) -> Trigger {
    Trigger::Interval {
        every: Duration::from_secs(seconds),
        starts_at: instant(1_800_000_000),
    }
}

fn definition(title: &str, trigger: Trigger) -> TaskDefinition {
    TaskDefinition {
        title: TaskTitle::parse(title).unwrap(),
        prompt: TaskPrompt::parse("do the thing").unwrap(),
        project_id: ProjectId::parse("project-1").unwrap(),
        thread_id: None,
        trigger,
        launch: LaunchSettings::new(Default::default()).unwrap(),
    }
}

fn wrap(case: impl Into<TaskEventCase>) -> v1alpha1::TaskEvent {
    v1alpha1::TaskEvent {
        event: Some(case.into()),
    }
}

fn id() -> String {
    TASK.to_owned()
}

fn created(enabled: bool) -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskCreated {
        identity: MessageField::some(v1alpha1::TaskIdentity {
            id: id(),
            key: TASK_KEY.to_owned(),
            version: v1alpha1::TaskIdentityVersion::TASK_IDENTITY_VERSION_V1.into(),
        }),
        definition: MessageField::some((&definition("first", interval(60))).into()),
        enabled,
        timer_revision: 1,
    })
}

fn updated(definition: &TaskDefinition, timer_revision: u64, timing_changed: bool) -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskUpdated {
        task_id: id(),
        definition: MessageField::some(definition.into()),
        timer_revision,
        timing_changed,
    })
}

fn removed() -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskRemoved { task_id: id() })
}

fn enabled() -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskEnabled { task_id: id() })
}

fn disabled() -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskDisabled { task_id: id() })
}

fn bound(thread: &str) -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskThreadBound {
        task_id: id(),
        thread_id: thread.to_owned(),
    })
}

fn occurrence(timer_revision: u64, sequence: u64) -> Occurrence {
    Occurrence {
        schedule_id: key().schedule_id(timer_revision),
        sequence,
        at: instant(1_800_000_060),
    }
}

fn started(run: &str, occurrence: Option<&Occurrence>) -> v1alpha1::TaskEvent {
    let source = match occurrence {
        Some(occurrence) => TaskRunStartedSource::from(v1alpha1::Occurrence::from(occurrence)),
        None => TaskRunStartedSource::from(v1alpha1::ManualRun {}),
    };
    wrap(v1alpha1::TaskRunStarted {
        task_id: id(),
        run_id: run.to_owned(),
        started_at: MessageField::some(instant(1_800_000_061).to_proto()),
        source: Some(source),
    })
}

fn finished(run: &str) -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskRunFinished {
        task_id: id(),
        run_id: run.to_owned(),
        outcome: v1alpha1::RunOutcome::RUN_OUTCOME_SUCCEEDED.into(),
        finished_at: MessageField::some(instant(1_800_000_090).to_proto()),
        error: None,
    })
}

fn skipped(occurrence: &Occurrence) -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskOccurrenceSkipped {
        task_id: id(),
        occurrence: MessageField::some(occurrence.into()),
    })
}

fn create(enabled: bool) -> CreateTask {
    CreateTask {
        key: TaskKey::parse(TASK_KEY).unwrap(),
        stream: key(),
        definition: definition("first", interval(60)),
        enabled,
    }
}

fn start(run: &str, source: RunSource) -> StartTaskRun {
    StartTaskRun {
        stream: key(),
        run_id: RunId::parse(run).unwrap(),
        source,
        started_at: instant(1_800_000_061),
    }
}

fn finish(run: &str) -> FinishTaskRun {
    FinishTaskRun {
        stream: key(),
        run_id: RunId::parse(run).unwrap(),
        succeeded: true,
        error: None,
        finished_at: instant(1_800_000_090),
    }
}

fn skip(occurrence: Occurrence) -> SkipTaskOccurrence {
    SkipTaskOccurrence {
        stream: key(),
        occurrence,
    }
}

#[test]
fn create_starts_the_first_timer_revision() {
    TestCase::<CreateTask>::new()
        .given_no_history()
        .when(create(true))
        .then([created(true)]);
    TestCase::<CreateTask>::new()
        .given_no_history()
        .when(create(false))
        .then([created(false)]);
}

#[test]
fn a_task_id_is_used_once() {
    TestCase::<CreateTask>::new()
        .given([created(true)])
        .when(create(true))
        .then_error(TaskRefusalError::AlreadyExists);
    TestCase::<CreateTask>::new()
        .given([created(true), removed()])
        .when(create(true))
        .then_terminal(state::TaskTerminalReason::Removed);
}

#[test]
fn restoring_a_task_preserves_its_timing_and_terminal_reason() {
    let present = state::TaskStateView::default().evolve(&created(true)).unwrap();
    let restored = state::TaskStateView::try_from(present.as_ref().clone()).unwrap();
    let renamed = definition("renamed", interval(60));
    TestCase::<UpdateTask>::new()
        .given_state(restored)
        .when(UpdateTask {
            stream: key(),
            definition: renamed.clone(),
        })
        .then([updated(&renamed, 1, false)]);

    let tombstone = present.evolve(&removed()).unwrap();
    TestCase::<CreateTask>::new()
        .given_state(state::TaskStateView::try_from(tombstone.as_ref().clone()).unwrap())
        .when(create(true))
        .then_terminal(state::TaskTerminalReason::Removed);
}

#[test]
fn restoring_a_task_rejects_unknown_lifecycle_and_invalid_timing() {
    let present = state::TaskStateView::default().evolve(&created(true)).unwrap();
    let mut payload = present.as_ref().clone();
    payload.lifecycle = Some(buffa::EnumValue::from(-7));
    assert_eq!(
        state::TaskStateView::try_from(payload),
        Err(state::EvolveError::InvalidField("lifecycle"))
    );

    let mut payload = present.as_ref().clone();
    payload.definition.as_option_mut().unwrap().trigger = MessageField::none();
    let invalid = wrap(v1alpha1::TaskUpdated {
        task_id: id(),
        definition: payload.definition.clone(),
        timer_revision: 2,
        timing_changed: true,
    });
    let expected = Err(state::EvolveError::Definition(DefinitionError::Trigger(
        TriggerError::Missing,
    )));
    assert_eq!(state::TaskStateView::try_from(payload), expected);
    assert_eq!(present.evolve(&invalid), expected);
}

#[test]
fn only_a_timing_change_moves_the_timer_revision() {
    let renamed = definition("renamed", interval(60));
    TestCase::<UpdateTask>::new()
        .given([created(true)])
        .when(UpdateTask {
            stream: key(),
            definition: renamed.clone(),
        })
        .then([updated(&renamed, 1, false)]);
    let retimed = definition("first", interval(120));
    TestCase::<UpdateTask>::new()
        .given([created(true)])
        .when(UpdateTask {
            stream: key(),
            definition: retimed.clone(),
        })
        .then([updated(&retimed, 2, true)]);
}

#[test]
fn commands_on_a_missing_or_removed_task_are_refused() {
    TestCase::<UpdateTask>::new()
        .given_no_history()
        .when(UpdateTask {
            stream: key(),
            definition: definition("first", interval(60)),
        })
        .then_error(TaskRefusalError::NotFound);
    TestCase::<EnableTask>::new()
        .given_no_history()
        .when(EnableTask { stream: key() })
        .then_error(TaskRefusalError::NotFound);
    TestCase::<DisableTask>::new()
        .given([created(true), removed()])
        .when(DisableTask { stream: key() })
        .then_terminal(state::TaskTerminalReason::Removed);
    TestCase::<RemoveTask>::new()
        .given([created(true), removed()])
        .when(RemoveTask { stream: key() })
        .then_terminal(state::TaskTerminalReason::Removed);
    TestCase::<BindTaskThread>::new()
        .given_no_history()
        .when(BindTaskThread {
            stream: key(),
            thread_id: ThreadId::parse("thread-1").unwrap(),
        })
        .then_error(TaskRefusalError::NotFound);
    TestCase::<StartTaskRun>::new()
        .given([created(true), removed()])
        .when(start(RUN_1, RunSource::Manual))
        .then_terminal(state::TaskTerminalReason::Removed);
    TestCase::<FinishTaskRun>::new()
        .given_no_history()
        .when(finish(RUN_1))
        .then_error(TaskRefusalError::NotFound);
    TestCase::<SkipTaskOccurrence>::new()
        .given_no_history()
        .when(skip(occurrence(1, 1)))
        .then_error(TaskRefusalError::NotFound);
}

#[test]
fn enable_and_disable_reverse_each_other() {
    TestCase::<DisableTask>::new()
        .given([created(true)])
        .when(DisableTask { stream: key() })
        .then([disabled()]);
    TestCase::<EnableTask>::new()
        .given([created(true), disabled()])
        .when(EnableTask { stream: key() })
        .then([enabled()]);
    TestCase::<EnableTask>::new()
        .given([created(true)])
        .when(EnableTask { stream: key() })
        .then_error(TaskRefusalError::AlreadyEnabled);
    TestCase::<DisableTask>::new()
        .given([created(false)])
        .when(DisableTask { stream: key() })
        .then_error(TaskRefusalError::AlreadyDisabled);
}

#[test]
fn remove_leaves_a_tombstone() {
    TestCase::<RemoveTask>::new()
        .given([created(true)])
        .when(RemoveTask { stream: key() })
        .then([removed()]);
}

#[test]
fn binding_a_thread_is_recorded_once() {
    let command = BindTaskThread {
        stream: key(),
        thread_id: ThreadId::parse("thread-1").unwrap(),
    };
    TestCase::<BindTaskThread>::new()
        .given([created(true)])
        .when(command.clone())
        .then([bound("thread-1")]);
    TestCase::<BindTaskThread>::new()
        .given([created(true), bound("thread-1")])
        .when(command)
        .then_error(TaskRefusalError::ThreadAlreadyBound);
}

#[test]
fn an_occurrence_of_the_current_timer_starts_a_run() {
    let first = occurrence(1, 1);
    TestCase::<StartTaskRun>::new()
        .given([created(true)])
        .when(start(RUN_1, RunSource::Occurrence(first.clone())))
        .then([started(RUN_1, Some(&first))]);
}

#[test]
fn a_redelivered_occurrence_is_refused_whatever_happened_to_it() {
    let first = occurrence(1, 1);
    for history in [
        vec![created(true), started(RUN_1, Some(&first))],
        vec![created(true), started(RUN_1, Some(&first)), finished(RUN_1)],
        vec![created(true), skipped(&first)],
        vec![created(true), skipped(&occurrence(1, 2))],
        vec![created(true), skipped(&first), disabled()],
        vec![created(true), skipped(&first), disabled(), enabled()],
    ] {
        TestCase::<StartTaskRun>::new()
            .given(history.clone())
            .when(start(RUN_2, RunSource::Occurrence(first.clone())))
            .then_error(TaskRefusalError::OccurrenceConsumed);
        TestCase::<SkipTaskOccurrence>::new()
            .given(history)
            .when(skip(first.clone()))
            .then_error(TaskRefusalError::OccurrenceConsumed);
    }
}

#[test]
fn a_redelivery_stays_refused_after_later_runs_and_edits_that_keep_the_timer() {
    let renamed = definition("renamed", interval(60));
    TestCase::<StartTaskRun>::new()
        .given([
            created(true),
            started(RUN_1, Some(&occurrence(1, 1))),
            finished(RUN_1),
            updated(&renamed, 1, false),
            started(RUN_2, None),
            finished(RUN_2),
        ])
        .when(start(RUN_3, RunSource::Occurrence(occurrence(1, 1))))
        .then_error(TaskRefusalError::OccurrenceConsumed);
}

#[test]
fn a_replaced_timer_cannot_start_a_run_and_the_new_one_counts_from_the_beginning() {
    let retimed = definition("first", interval(120));
    let history = [created(true), skipped(&occurrence(1, 7)), updated(&retimed, 2, true)];
    TestCase::<StartTaskRun>::new()
        .given(history.clone())
        .when(start(RUN_1, RunSource::Occurrence(occurrence(1, 8))))
        .then_error(TaskRefusalError::StaleSchedule);
    TestCase::<SkipTaskOccurrence>::new()
        .given(history.clone())
        .when(skip(occurrence(1, 8)))
        .then_error(TaskRefusalError::StaleSchedule);
    let fresh = occurrence(2, 1);
    TestCase::<StartTaskRun>::new()
        .given(history)
        .when(start(RUN_1, RunSource::Occurrence(fresh.clone())))
        .then([started(RUN_1, Some(&fresh))]);
}

#[test]
fn another_owners_timer_is_stale() {
    let mut foreign = occurrence(1, 1);
    foreign.schedule_id = TaskStreamId::new(owner("bob"), TaskId::parse(TASK).unwrap()).schedule_id(1);
    TestCase::<StartTaskRun>::new()
        .given([created(true)])
        .when(start(RUN_1, RunSource::Occurrence(foreign)))
        .then_error(TaskRefusalError::StaleSchedule);
    assert!(ScheduleOwner::from_principal(&owner("alice")).owns(&key().schedule_id(1)));
}

#[test]
fn one_run_is_active_at_a_time() {
    for source in [RunSource::Manual, RunSource::Occurrence(occurrence(1, 2))] {
        TestCase::<StartTaskRun>::new()
            .given([created(true), started(RUN_1, None)])
            .when(start(RUN_2, source))
            .then_error(TaskRefusalError::RunAlreadyActive);
    }
}

#[test]
fn a_missed_run_can_be_skipped_while_another_is_active() {
    let second = occurrence(1, 2);
    TestCase::<SkipTaskOccurrence>::new()
        .given([created(true), started(RUN_1, None)])
        .when(skip(second.clone()))
        .then([skipped(&second)]);
}

#[test]
fn the_last_run_id_is_not_reused() {
    TestCase::<StartTaskRun>::new()
        .given([created(true), started(RUN_1, None), finished(RUN_1)])
        .when(start(RUN_1, RunSource::Manual))
        .then_error(TaskRefusalError::RunIdAlreadyUsed);
}

#[test]
fn a_disabled_task_runs_by_hand_only() {
    TestCase::<StartTaskRun>::new()
        .given([created(false)])
        .when(start(RUN_1, RunSource::Occurrence(occurrence(1, 1))))
        .then_error(TaskRefusalError::Disabled);
    TestCase::<StartTaskRun>::new()
        .given([created(false)])
        .when(start(RUN_1, RunSource::Manual))
        .then([started(RUN_1, None)]);
}

#[test]
fn finish_records_only_the_active_run() {
    TestCase::<FinishTaskRun>::new()
        .given([created(true), started(RUN_1, None)])
        .when(finish(RUN_1))
        .then([finished(RUN_1)]);
    TestCase::<FinishTaskRun>::new()
        .given([created(true), started(RUN_1, None)])
        .when(finish(RUN_2))
        .then_error(TaskRefusalError::RunNotActive);
    TestCase::<FinishTaskRun>::new()
        .given([created(true), started(RUN_1, None), finished(RUN_1)])
        .when(finish(RUN_1))
        .then_error(TaskRefusalError::RunNotActive);
}

fn armed(timer_revision: u64) -> v1alpha1::TaskEvent {
    wrap(v1alpha1::TaskTimerStatusRecorded {
        task_id: id(),
        timer_revision,
        status: MessageField::some(v1alpha1::TimerStatus {
            kind: Some(TimerStatusKind::from(v1alpha1::timer_status::Armed {})),
        }),
    })
}

#[test]
fn timer_status_applies_to_the_current_timer_once() {
    let record = |timer_revision| RecordTimerStatus {
        stream: key(),
        timer_revision,
        outcome: TimerOutcome::Armed,
    };
    TestCase::<RecordTimerStatus>::new()
        .given([created(true)])
        .when(record(1))
        .then([armed(1)]);
    TestCase::<RecordTimerStatus>::new()
        .given([created(true), armed(1)])
        .when(record(1))
        .then_error(TaskRefusalError::Unchanged);
    TestCase::<RecordTimerStatus>::new()
        .given([created(true), updated(&definition("first", interval(120)), 2, true)])
        .when(record(1))
        .then_error(TaskRefusalError::Unchanged);
}

#[test]
fn values_outside_their_bounds_are_refused() {
    assert!(Instant::new(59, 999_999_999).is_ok());
    assert!(Instant::new(59, 1_000_000_000).is_err());
    let uuid = TASK.trim_start_matches("tsk_");
    for foreign in [
        "",
        uuid,
        RUN_1,
        "tsk_",
        "tsk_01JGABCDEFGHJKMNPQRSTVWXYZ",
        &format!("tsk_{}", uuid.replace('-', "")),
    ] {
        assert!(TaskId::parse(foreign).is_err(), "{foreign}");
    }
    assert_eq!(TaskId::parse(TASK).unwrap().to_string(), TASK);
    assert!(RunId::parse(TASK).is_err());
    assert_eq!(RunId::parse(RUN_1).unwrap().to_string(), RUN_1);
    assert!(TaskTitle::parse("  ").is_err());
    assert!(TaskPrompt::parse("x".repeat(64 * 1024 + 1)).is_err());
    assert!(RunError::parse("x".repeat(4 * 1024 + 1)).is_err());
    let trigger = |seconds, weekday, zone: &str| {
        let kind = |every| v1alpha1::Trigger { kind: Some(every) };
        [
            Trigger::try_from(Some(&kind(
                v1alpha1::trigger::Interval {
                    every: MessageField::some(buffa_types::google::protobuf::Duration {
                        seconds,
                        ..Default::default()
                    }),
                    starts_at: MessageField::some(instant(0).to_proto()),
                }
                .into(),
            ))),
            Trigger::try_from(Some(&kind(
                v1alpha1::trigger::FixedTime {
                    hour: 9,
                    minute: 30,
                    weekdays: vec![weekday],
                    time_zone: zone.to_owned(),
                }
                .into(),
            ))),
        ]
    };
    assert!(trigger(60, 6, "America/New_York").iter().all(Result::is_ok));
    assert!(trigger(59, 7, "America/New_York").iter().all(Result::is_err));
    assert!(trigger(-60, 1, "Nowhere/City")[1].is_err());
}

#[test]
fn a_definition_survives_the_wire() {
    let original = definition(
        "first",
        Trigger::FixedTime {
            hour: 9,
            minute: 30,
            weekdays: BTreeSet::from([0, 3]),
            time_zone: "Europe/Madrid".parse().unwrap(),
        },
    );
    let wire = v1alpha1::TaskDefinition::from(&original);
    assert_eq!(TaskDefinition::try_from(Some(&wire)).unwrap(), original);
}

#[test]
fn a_task_id_is_derived_from_its_key_by_the_recorded_rule() {
    // The literals pin version 1. A change here gives existing tasks new ids.
    assert_eq!(
        TaskKey::parse(TASK_KEY).unwrap().identity(),
        v1alpha1::TaskIdentity {
            id: TASK.to_owned(),
            key: TASK_KEY.to_owned(),
            version: v1alpha1::TaskIdentityVersion::TASK_IDENTITY_VERSION_V1.into(),
        }
    );
    assert_eq!(TaskKey::parse(""), Err(TaskKeyError::Empty));
    assert_eq!(TaskKey::parse("a\nb"), Err(TaskKeyError::ContainsControlCharacter));
    assert_eq!(TaskKey::parse(&"x".repeat(1025)), Err(TaskKeyError::TooLong));
}

#[test]
fn a_recorded_identity_is_replayed_as_written() {
    let replay = |identity: Option<v1alpha1::TaskIdentity>| {
        let mut event = created(true);
        if let Some(TaskEventCase::TaskCreated(created)) = &mut event.event {
            created.identity = identity.map_or_else(MessageField::none, MessageField::some);
        }
        TaskStateView::default().evolve(&event)
    };
    let mut identity = TaskKey::parse(TASK_KEY).unwrap().identity();
    // Not what the key derives today, so replay must not have derived it again.
    identity.id = "tsk_0190b6a0-0000-7000-8000-000000000009".to_owned();
    let state = replay(Some(identity.clone())).unwrap();
    assert_eq!(state.identity.as_option(), Some(&identity));
    assert_eq!(TaskStateView::try_from(state.as_ref().clone()).unwrap(), state);

    assert_eq!(replay(None).unwrap_err(), EvolveError::MissingField("identity"));
    for unknown in [0, 2] {
        identity.version = buffa::EnumValue::from(unknown);
        assert_eq!(
            replay(Some(identity.clone())).unwrap_err(),
            EvolveError::UnknownIdentityVersion
        );
        let mut snapshot = state.as_ref().clone();
        snapshot.identity = MessageField::some(identity.clone());
        assert_eq!(
            TaskStateView::try_from(snapshot),
            Err(EvolveError::UnknownIdentityVersion)
        );
    }
}
