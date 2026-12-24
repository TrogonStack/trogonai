use chrono::{DateTime, Utc};
use trogon_decider_runtime::{Event, EventEncode, EventId, EventType, Headers, StreamEvent};
use trogonai_proto::files::imports::v1alpha1;
use uuid::Uuid;

use super::*;

fn position(value: u64) -> StreamPosition {
    StreamPosition::try_new(value).expect("a position")
}

fn stored(sequence: u64, r#type: &str, content: Vec<u8>) -> StreamEvent {
    StreamEvent {
        stream_id: "import".to_owned(),
        event: Event {
            id: EventId::new(Uuid::now_v7()),
            r#type: r#type.to_owned(),
            content,
            headers: Headers::empty(),
        },
        stream_position: position(sequence),
        recorded_at: DateTime::<Utc>::UNIX_EPOCH,
    }
}

fn shared(sequence: u64) -> StreamEvent {
    let event = v1alpha1::FileImportEvent {
        event: v1alpha1::FileImportShared::default().into(),
    };
    stored(
        sequence,
        event.event_type().expect("an event type"),
        event.encode().expect("an encoded event"),
    )
}

fn response(events: Vec<StreamEvent>) -> ReadStreamResponse {
    ReadStreamResponse {
        current_position: events.last().map(|event| event.stream_position),
        events,
    }
}

#[test]
fn files_only_history_reads() {
    let read = reject_foreign(response(vec![shared(1), shared(2)])).expect("a files-only history");
    assert_eq!(read.events.len(), 2);
}

#[test]
fn foreign_event_is_refused_at_its_position() {
    let error = reject_foreign(response(vec![
        shared(1),
        stored(2, "other.v1.Thing", Vec::new()),
        shared(3),
    ]))
    .expect_err("a foreign event");
    assert!(matches!(error, StrictReadError::Foreign { position: at } if at == position(2)));
}

#[test]
fn undecodable_files_event_is_left_to_the_replay() {
    let mut broken = shared(1);
    broken.event.content = vec![0xff, 0xff, 0xff];
    assert!(reject_foreign(response(vec![broken])).is_ok());
}
