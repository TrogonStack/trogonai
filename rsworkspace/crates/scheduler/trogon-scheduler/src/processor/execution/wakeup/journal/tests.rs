mod codec_properties_tests;

use serde_json::{Value, json};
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

fn prepared_fixture() -> PreparedWakeup {
    let schedule_id = ScheduleId::from(Uuid::from_u128(9));
    let command_id = CommandId::new(Uuid::from_u128(7));
    PreparedWakeup::from_request(
        command_id,
        &AppendStreamRequest {
            stream_id: &schedule_id,
            stream_write_precondition: StreamWritePrecondition::At(StreamPosition::try_new(4).unwrap()),
            events: (0..2)
                .map(|index| Event {
                    id: command_id.event_id(index),
                    r#type: "test.journal.v1.Recorded".into(),
                    content: vec![u8::try_from(index).unwrap(), 8],
                    headers: Headers::from_entries([("source", "original"), ("trace", "kept")]).unwrap(),
                })
                .collect(),
        },
    )
    .unwrap()
}

#[test]
fn journal_serialization_preserves_pending_and_confirmed_requests() {
    let prepared = prepared_fixture();
    for receipt in [None, Some(StreamPosition::try_new(12).unwrap())] {
        let entry = WakeupJournalEntry::new(prepared.clone(), 19, receipt).unwrap();
        let restored = WakeupJournalEntry::decode(
            &entry.encode().unwrap(),
            19,
            prepared.command_id(),
            prepared.request().stream_id,
        )
        .unwrap();
        assert_eq!(restored, entry);
        assert_eq!(restored.prepared().request(), prepared.request());
    }
}

fn replaced(value: &Value, pointer: &str, replacement: Value) -> Value {
    let mut changed = value.clone();
    *changed.pointer_mut(pointer).unwrap() = replacement;
    changed
}

#[test]
fn journal_decode_rejects_malformed_or_misidentified_records() {
    let prepared = prepared_fixture();
    let entry = WakeupJournalEntry::new(prepared.clone(), 19, None).unwrap();
    let encoded = entry.encode().unwrap();
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    let mut unknown = value.clone();
    unknown["unexpected"] = json!(true);
    let invalid = [
        replaced(&value, "/version", json!(2)),
        replaced(&value, "/command_id", json!(CommandId::new(Uuid::from_u128(8)))),
        replaced(
            &value,
            "/schedule_id",
            json!(ScheduleId::from(Uuid::from_u128(10)).storage_key()),
        ),
        replaced(&value, "/guard", json!("Any")),
        replaced(&value, "/guard", json!({"At": 0})),
        replaced(&value, "/events", json!([])),
        replaced(&value, "/events/0/id", value["events"][1]["id"].clone()),
        replaced(&value, "/events/1/id", value["events"][0]["id"].clone()),
        replaced(&value, "/events/0/type", json!("")),
        replaced(
            &value,
            "/events/0/headers",
            json!([["source", "first"], ["source", "second"]]),
        ),
        replaced(&value, "/events/0/headers", json!([["", "value"]])),
        replaced(&value, "/events/0/headers", json!([["bad\rname", "value"]])),
        replaced(&value, "/events/0/headers", json!([["source", "bad\r\nvalue"]])),
        replaced(&value, "/confirmed", json!(0)),
        replaced(&value, "/confirmed", json!(4)),
        unknown,
    ];
    for (index, invalid) in invalid.into_iter().enumerate() {
        assert!(
            matches!(
                WakeupJournalEntry::decode(
                    &serde_json::to_vec(&invalid).unwrap(),
                    19,
                    prepared.command_id(),
                    prepared.request().stream_id
                ),
                Err(WakeupJournalError::InvalidRecord)
            ),
            "invalid record case {index} was accepted"
        );
    }
    assert!(matches!(
        WakeupJournalEntry::decode(&encoded, 0, prepared.command_id(), prepared.request().stream_id),
        Err(WakeupJournalError::InvalidRecord)
    ));
    assert!(matches!(
        WakeupJournalEntry::decode(b"{", 19, prepared.command_id(), prepared.request().stream_id),
        Err(WakeupJournalError::InvalidRecord)
    ));
}

#[test]
fn journal_configuration_rejects_eviction_expiry_and_alternate_sources() {
    let baseline = journal_stream_config();
    validate_config(&baseline).unwrap();
    let changes: &[fn(&mut stream::Config)] = &[
        |c| c.name.push_str("_OTHER"),
        |c| c.subjects = vec!["other.>".into()],
        |c| c.storage = stream::StorageType::Memory,
        |c| c.retention = stream::RetentionPolicy::Interest,
        |c| c.discard = stream::DiscardPolicy::Old,
        |c| c.discard_new_per_subject = true,
        |c| c.max_age = Duration::from_secs(1),
        |c| c.max_messages = 1,
        |c| c.max_messages = 0,
        |c| c.max_bytes = 1024,
        |c| c.max_bytes = 0,
        |c| c.max_messages_per_subject = 2,
        |c| c.allow_rollup = true,
        |c| c.allow_direct = true,
        |c| c.deny_delete = false,
        |c| c.deny_purge = false,
        |c| c.sealed = true,
        |c| c.allow_message_ttl = true,
        |c| c.subject_delete_marker_ttl = Some(Duration::from_secs(1)),
        |c| c.mirror = Some(stream::Source::default()),
        |c| c.sources = Some(vec![stream::Source::default()]),
        |c| {
            c.republish = Some(stream::Republish {
                source: "other.>".into(),
                destination: "copy.>".into(),
                headers_only: false,
            })
        },
        |c| {
            c.subject_transform = Some(stream::SubjectTransform {
                source: "other.>".into(),
                destination: "mapped.>".into(),
            })
        },
    ];
    for change in changes {
        let mut incompatible = baseline.clone();
        change(&mut incompatible);
        assert!(
            matches!(
                validate_config(&incompatible),
                Err(WakeupJournalError::InvalidConfiguration)
            ),
            "incompatible journal configuration was accepted"
        );
    }
}
