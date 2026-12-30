use buffa::{EnumValue, MessageField};
use trogon_decider::testing::TestCase;
use trogonai_proto::scheduler::schedules::{state_v1, v1};

use super::*;
use crate::commands::domain::{
    Delivery, MessageContent, MessageEnvelope, Schedule as DomainSchedule, ScheduleEventDelivery,
    ScheduleEventSchedule, ScheduleEventStatus, ScheduleHeaders, ScheduleMessage,
};

fn schedule_id(id: &str) -> ScheduleId {
    ScheduleId::parse(id).unwrap()
}

fn pause_job_command(id: &str) -> PauseSchedule {
    PauseSchedule::new(ScheduleId::parse(id).unwrap())
}

fn create_schedule(id: &str, status: ScheduleEventStatus) -> crate::CreateSchedule {
    crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status,
        schedule: DomainSchedule::every(std::time::Duration::from_secs(30)).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: ScheduleMessage {
            content: MessageContent::from_static(r#"{"kind":"heartbeat"}"#),
            headers: ScheduleHeaders::default(),
        },
    }
}

fn added(id: &str) -> v1::ScheduleEvent {
    let command = create_schedule(id, ScheduleEventStatus::Scheduled);

    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleCreated {
                schedule_id: command.id.to_string(),
                status: buffa::MessageField::some(v1::ScheduleStatus::from(command.status)),
                schedule: buffa::MessageField::some(
                    v1::Schedule::try_from(&ScheduleEventSchedule::from(&command.schedule)).unwrap(),
                ),
                delivery: buffa::MessageField::some(
                    v1::Delivery::try_from(&ScheduleEventDelivery::from(&command.delivery)).unwrap(),
                ),
                message: buffa::MessageField::some(v1::Message::from(&MessageEnvelope::from(&command.message))),
            }
            .into(),
        ),
    }
}

fn paused(id: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::SchedulePaused {
                schedule_id: id.to_string(),
            }
            .into(),
        ),
    }
}

fn removed(id: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleRemoved {
                schedule_id: id.to_string(),
            }
            .into(),
        ),
    }
}

#[test]
fn given_when_then_supports_pause_job_decider() {
    TestCase::<PauseSchedule>::new()
        .given([added("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45")])
        .when(pause_job_command("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"))
        .then([paused("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45")]);
}

#[test]
fn given_when_then_supports_pause_job_failures() {
    TestCase::<PauseSchedule>::new()
        .given([added("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45")])
        .given([paused("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45")])
        .when(pause_job_command("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"))
        .then_error(PauseScheduleError::AlreadyPaused {
            id: ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45").unwrap(),
        });
}

#[test]
fn given_when_then_rejects_pausing_missing_jobs() {
    TestCase::<PauseSchedule>::new()
        .given_no_history()
        .when(pause_job_command("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"))
        .then_error(PauseScheduleError::ScheduleNotFound {
            id: ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45").unwrap(),
        });
}

#[test]
fn given_when_then_rejects_pausing_deleted_jobs() {
    TestCase::<PauseSchedule>::new()
        .given([added("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45")])
        .given([paused("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45")])
        .given([removed("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45")])
        .when(pause_job_command("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"))
        .then_error(PauseScheduleError::ScheduleDeleted {
            id: ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45").unwrap(),
        });
}

#[test]
fn decide_errors_display_user_facing_messages() {
    let id = ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45").unwrap();

    assert_eq!(
        PauseScheduleError::ScheduleNotFound { id: id.clone() }.to_string(),
        "schedule 'sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45' does not exist"
    );
    assert_eq!(
        PauseScheduleError::ScheduleDeleted { id: id.clone() }.to_string(),
        "schedule 'sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45' was deleted"
    );
    assert_eq!(
        PauseScheduleError::AlreadyPaused { id }.to_string(),
        "schedule 'sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45' is already paused"
    );
    assert_eq!(
        PauseScheduleError::Lifecycle(LifecycleError::Missing).to_string(),
        "state value is missing"
    );
    assert_eq!(
        PauseScheduleError::Lifecycle(LifecycleError::Unknown(42)).to_string(),
        "unknown state value: 42"
    );
}

#[test]
fn decide_rejects_invalid_state_values() {
    TestCase::<PauseSchedule>::new()
        .given_state(state_v1::State {
            completed: None,
            state: None,
            last_occurrence_at: MessageField::default(),
            last_occurrence_sequence: None,
            schedule: MessageField::default(),
            pending_occurrence_at: MessageField::default(),
        })
        .when(pause_job_command("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"))
        .then_error(PauseScheduleError::Lifecycle(LifecycleError::Missing));

    TestCase::<PauseSchedule>::new()
        .given_state(state_v1::State {
            completed: None,
            state: Some(EnumValue::from(123)),
            last_occurrence_at: MessageField::default(),
            last_occurrence_sequence: None,
            schedule: MessageField::default(),
            pending_occurrence_at: MessageField::default(),
        })
        .when(pause_job_command("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"))
        .then_error(PauseScheduleError::Lifecycle(LifecycleError::Unknown(123)));

    TestCase::<PauseSchedule>::new()
        .given_state(state_v1::State {
            completed: None,
            state: Some(EnumValue::from(state_v1::StateValue::STATE_VALUE_UNSPECIFIED)),
            last_occurrence_at: MessageField::default(),
            last_occurrence_sequence: None,
            schedule: MessageField::default(),
            pending_occurrence_at: MessageField::default(),
        })
        .when(pause_job_command("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"))
        .then_error(PauseScheduleError::Lifecycle(LifecycleError::Unknown(0)));
}
