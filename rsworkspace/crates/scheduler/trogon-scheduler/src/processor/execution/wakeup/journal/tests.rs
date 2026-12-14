use trogon_decider_runtime::{AppendStreamRequest, Event, EventId, Headers, StreamPosition, StreamWritePrecondition};
use uuid::Uuid;

use super::*;

#[test]
fn journal_prepared_request_preserves_the_original_guard_and_envelope() {
    let id = ScheduleId::from(Uuid::from_u128(9));
    let command = CommandId::new(Uuid::from_u128(7));
    let request = AppendStreamRequest {
        stream_id: &id,
        stream_write_precondition: StreamWritePrecondition::At(StreamPosition::try_new(4).unwrap()),
        events: vec![Event {
            id: command.event_id(0),
            r#type: "test.journal.v1.Recorded".into(),
            content: vec![1, 2, 3],
            headers: Headers::from_entries([("source", "first-attempt")]).unwrap(),
        }],
    };
    let prepared = PreparedWakeup::from_request(command, &request).unwrap();
    assert_eq!(prepared.request(), request);
    assert_ne!(prepared.request().events[0].id, EventId::new(Uuid::from_u128(1)));
}
