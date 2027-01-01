use std::time::Duration;

use buffa::Message;
use trogon_decider::{EventEncode, EventType};
use trogon_decider_testing::TestCase;
use trogonai_scheduler_proto::v1;

use super::domain::{
    CatchupWindow, Delivery, MessageContent, Schedule, ScheduleEventStatus, ScheduleHeaders, ScheduleId,
    ScheduleMessage, SchedulePaused, ScheduleRemoved, ScheduleResumed,
};
use super::{CommandWireError, CreateSchedule, PauseSchedule, RemoveSchedule, ResumeSchedule};

const ID: &str = "sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45";

#[test]
fn create_preserves_a_zero_catchup_window_through_command_and_stored_event() {
    let command = CreateSchedule {
        id: ScheduleId::parse(ID).unwrap(),
        status: ScheduleEventStatus::Paused,
        schedule: Schedule::every(Duration::from_secs(30)).unwrap(),
        catchup_window: Some(CatchupWindow::new(Duration::ZERO).unwrap()),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: ScheduleMessage {
            content: MessageContent::with_content_type("heartbeat", "text/plain"),
            headers: ScheduleHeaders::new([("X-Trace", "abc")]).unwrap(),
        },
    };
    let wire = v1::CreateSchedule::try_from(&command).unwrap();
    let decoded =
        CreateSchedule::try_from(v1::CreateSchedule::decode_from_slice(&wire.encode_to_vec()).unwrap()).unwrap();
    assert_eq!(decoded.id, command.id);
    assert_eq!(decoded.status, command.status);
    assert_eq!(decoded.schedule, command.schedule);
    assert_eq!(decoded.catchup_window, command.catchup_window);
    assert_eq!(decoded.delivery, command.delivery);
    assert_eq!(decoded.message, command.message);

    let expected = v1::ScheduleCreated {
        schedule_id: wire.schedule_id,
        status: wire.status,
        schedule: wire.schedule,
        delivery: wire.delivery,
        message: wire.message,
    };
    let stored = TestCase::<CreateSchedule>::new()
        .given_no_history()
        .when(decoded)
        .then([v1::ScheduleEvent {
            event: Some(expected.clone().into()),
        }]);
    let event = &stored.then_events()[0];
    assert_eq!(
        event.event_type().unwrap(),
        "trogonai.scheduler.schedules.v1.ScheduleCreated"
    );
    assert_eq!(EventEncode::encode(event).unwrap(), expected.encode_to_vec());
}

#[test]
fn lifecycle_commands_encode_the_canonical_object_id() {
    let id = ScheduleId::parse(ID).unwrap();
    let bytes: &[u8] = b"\x0a\x28sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45";
    assert_eq!(
        v1::PauseSchedule::from(&PauseSchedule::new(id.clone())).encode_to_vec(),
        bytes
    );
    assert_eq!(
        v1::ResumeSchedule::from(&ResumeSchedule::new(id.clone())).encode_to_vec(),
        bytes
    );
    assert_eq!(
        v1::RemoveSchedule::from(&RemoveSchedule::new(id)).encode_to_vec(),
        bytes
    );
}

#[test]
fn recorded_lifecycle_ids_accept_legacy_bytes_without_weakening_admission() {
    let legacy = b"\x0a\x240198fa2f-6d0a-7b1a-8cf9-f762e73a1c45";
    let paused = v1::SchedulePaused::decode_from_slice(legacy).unwrap();
    let resumed = v1::ScheduleResumed::decode_from_slice(legacy).unwrap();
    let removed = v1::ScheduleRemoved::decode_from_slice(legacy).unwrap();
    let id = ScheduleId::parse(ID).unwrap();
    assert_eq!(SchedulePaused::try_from(&paused).unwrap().id, id);
    assert_eq!(ScheduleResumed::try_from(&resumed).unwrap().id, id);
    assert_eq!(ScheduleRemoved::try_from(&removed).unwrap().id, id);
    assert!(matches!(
        PauseSchedule::try_from(v1::PauseSchedule::decode_from_slice(legacy).unwrap()),
        Err(CommandWireError::InvalidScheduleId(_))
    ));
    let malformed = v1::SchedulePaused::decode_from_slice(b"\x0a\x07sch_bad").unwrap();
    assert!(SchedulePaused::try_from(&malformed).is_err());
}
