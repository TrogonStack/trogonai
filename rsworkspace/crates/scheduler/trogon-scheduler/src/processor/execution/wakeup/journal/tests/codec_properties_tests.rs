use proptest::{
    collection::{btree_map, vec},
    prelude::*,
    test_runner::{Config, RngAlgorithm, RngSeed, TestCaseResult, TestRunner},
};
use serde_json::{Value, json};
use trogon_decider_runtime::{AppendStreamRequest, CommandId, Event, Headers, StreamPosition, StreamWritePrecondition};
use uuid::Uuid;

use super::super::{PreparedWakeup, WakeupJournalEntry, WakeupJournalError};
use crate::commands::domain::ScheduleId;

const CASES: u32 = 64;
const SEED: u64 = 0x5ced_2026_1219;

#[derive(Clone, Debug)]
struct EventInput {
    kind: String,
    content: Vec<u8>,
    headers: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
struct EntryInput {
    command: u128,
    schedule: u128,
    revision: u64,
    guard: Option<u64>,
    confirmed: Option<u64>,
    events: Vec<EventInput>,
}

impl EntryInput {
    fn command_id(&self) -> CommandId {
        CommandId::new(Uuid::from_u128(self.command))
    }

    fn schedule_id(&self) -> ScheduleId {
        ScheduleId::from(Uuid::from_u128(self.schedule))
    }

    fn entry(&self) -> WakeupJournalEntry {
        let schedule_id = self.schedule_id();
        let command_id = self.command_id();
        let request = AppendStreamRequest {
            stream_id: &schedule_id,
            stream_write_precondition: self.guard.map_or(StreamWritePrecondition::NoStream, |value| {
                StreamWritePrecondition::At(StreamPosition::try_new(value).expect("valid generated guard"))
            }),
            events: self
                .events
                .iter()
                .enumerate()
                .map(|(index, input)| Event {
                    id: command_id.event_id(index),
                    r#type: input.kind.clone(),
                    content: input.content.clone(),
                    headers: Headers::from_entries(input.headers.clone()).expect("valid generated headers"),
                })
                .collect(),
        };
        WakeupJournalEntry::new(
            PreparedWakeup::from_request(command_id, &request).expect("valid generated prepared request"),
            self.revision,
            self.confirmed
                .map(|value| StreamPosition::try_new(value).expect("valid generated confirmation")),
        )
        .expect("valid generated journal entry")
    }

    fn wire(&self) -> Value {
        serde_json::from_slice(&self.entry().encode().expect("valid entry encodes")).expect("encoder emits JSON")
    }

    fn decode(&self, bytes: &[u8], revision: u64) -> Result<WakeupJournalEntry, WakeupJournalError> {
        WakeupJournalEntry::decode(bytes, revision, self.command_id(), &self.schedule_id())
    }

    fn reject(&self, wire: Value, marker: &str) {
        let bytes = serde_json::to_vec(&wire).expect("JSON corruption serializes");
        assert!(
            matches!(
                self.decode(&bytes, self.revision),
                Err(WakeupJournalError::InvalidRecord)
            ),
            "{marker}"
        );
    }
}

fn inputs() -> impl Strategy<Value = EntryInput> {
    let event = (
        vec(any::<char>(), 1..25),
        vec(any::<u8>(), 0..65),
        btree_map("[a-zA-Z0-9_-]{1,12}", "[a-zA-Z0-9 _\\\"é]{0,24}", 0..5),
    )
        .prop_map(|(kind, content, headers)| EventInput {
            kind: kind.into_iter().collect(),
            content,
            headers: headers.into_iter().collect(),
        });
    (
        any::<u128>(),
        any::<u128>(),
        1..=u64::MAX,
        1..u64::MAX,
        any::<bool>(),
        any::<bool>(),
        vec(event, 1..5),
    )
        .prop_map(
            |(command, schedule, revision, position, at, confirmed, events)| EntryInput {
                command,
                schedule,
                revision,
                guard: at.then_some(position),
                confirmed: confirmed.then_some(position + 1),
                events,
            },
        )
}

fn edge_inputs() -> Vec<EntryInput> {
    let empty = EventInput {
        kind: "é\\\"\n事件".into(),
        content: vec![],
        headers: vec![],
    };
    let full = EventInput {
        kind: "test.事件\\\"\t".into(),
        content: vec![0, 1, 127, 255],
        headers: vec![("méta\\\"".into(), "".into()), ("source".into(), "é\\\"\t".into())],
    };
    let mut cases: Vec<_> = [
        (0, u128::MAX, 1, None, None),
        (u128::MAX, 0, u64::MAX, None, Some(u64::MAX)),
        (1, 2, u64::MAX, Some(1), Some(u64::MAX)),
        (2, 1, 1, Some(u64::MAX), None),
        (u128::MAX, u128::MAX, 1, Some(u64::MAX - 1), Some(u64::MAX)),
    ]
    .into_iter()
    .map(|(command, schedule, revision, guard, confirmed)| EntryInput {
        command,
        schedule,
        revision,
        guard,
        confirmed,
        events: vec![empty.clone(), full.clone()],
    })
    .collect();
    cases.extend([
        EntryInput {
            command: 3,
            schedule: 4,
            revision: 1,
            guard: None,
            confirmed: Some(1),
            events: vec![empty],
        },
        EntryInput {
            command: 4,
            schedule: 3,
            revision: 1,
            guard: Some(1),
            confirmed: Some(2),
            events: vec![full],
        },
    ]);
    cases
}

fn check_cases(check: impl Fn(EntryInput) -> TestCaseResult) {
    for input in edge_inputs() {
        check(input).expect("explicit edge witness failed");
    }
    let mut runner = TestRunner::new(Config {
        cases: CASES,
        rng_seed: RngSeed::Fixed(SEED),
        rng_algorithm: RngAlgorithm::ChaCha,
        failure_persistence: None,
        max_shrink_iters: 256,
        ..Config::default()
    });
    runner
        .run(&inputs(), check)
        .expect("finite generated codec cases failed");
}

#[test]
fn generated_semantic_round_trip() {
    check_cases(|input| {
        let entry = input.entry();
        let decoded = input.decode(&entry.encode().expect("valid entry encodes"), input.revision);
        prop_assert_eq!(decoded.ok(), Some(entry), "codec.round_trip");
        Ok(())
    });
}

#[test]
fn generated_v1_wire_mapping() {
    check_cases(|input| {
        let entry = input.entry();
        let actual = input.wire();
        let events: Vec<Value> = input
            .events
            .iter()
            .enumerate()
            .map(|(index, event)| {
                let mut headers = event.headers.clone();
                headers.sort_by(|left, right| left.0.cmp(&right.0));
                json!({"id": input.command_id().event_id(index), "type": event.kind,
                   "content": event.content, "headers": headers})
            })
            .collect();
        let guard = input
            .guard
            .map_or(json!("NoStream"), |position| json!({"At": position}));
        let expected = json!({
            "version": 1, "command_id": input.command_id(), "schedule_id": input.schedule_id().storage_key(),
            "guard": guard, "events": events, "confirmed": input.confirmed,
        });
        prop_assert_eq!(&actual, &expected, "codec.wire");
        let restored = input.decode(
            &serde_json::to_vec_pretty(&expected).expect("reference wire serializes"),
            input.revision,
        );
        prop_assert_eq!(restored.ok(), Some(entry), "codec.wire");
        Ok(())
    });
}

#[test]
fn generated_external_revision() {
    check_cases(|input| {
        let bytes = input.entry().encode().expect("valid entry encodes");
        let alternate = if input.revision == u64::MAX {
            1
        } else {
            input.revision + 1
        };
        let restored = input.decode(&bytes, alternate);
        prop_assert!(restored.is_ok(), "codec.revision");
        let restored = restored.expect("asserted successful external revision decode");
        prop_assert_eq!(restored.revision(), alternate, "codec.revision");
        let expected = input.entry();
        prop_assert_eq!(restored.prepared(), expected.prepared(), "codec.revision");
        prop_assert_eq!(restored.confirmed(), expected.confirmed(), "codec.revision");
        prop_assert_eq!(restored.encode().ok(), Some(bytes.clone()), "codec.revision");
        prop_assert!(
            matches!(input.decode(&bytes, 0), Err(WakeupJournalError::InvalidRecord)),
            "codec.revision"
        );
        Ok(())
    });
}

#[test]
fn generated_rejects_version() {
    check_cases(|input| {
        for version in [json!(0), json!(2), json!(255)] {
            let mut wire = input.wire();
            wire["version"] = version;
            input.reject(wire, "codec.reject.version");
        }
        Ok(())
    });
}

#[test]
fn generated_rejects_identity() {
    check_cases(|input| {
        let mut command = input.wire();
        command["command_id"] = json!(CommandId::new(Uuid::from_u128(input.command ^ 1)));
        input.reject(command, "codec.reject.identity");
        let mut schedule = input.wire();
        schedule["schedule_id"] = json!(ScheduleId::from(Uuid::from_u128(input.schedule ^ 1)).to_string());
        input.reject(schedule, "codec.reject.identity");
        let bytes = input.entry().encode().expect("valid entry encodes");
        let other_command = CommandId::new(Uuid::from_u128(input.command ^ 1));
        prop_assert!(
            WakeupJournalEntry::decode(&bytes, input.revision, other_command, &input.schedule_id()).is_err(),
            "codec.reject.identity"
        );
        let other_schedule = ScheduleId::from(Uuid::from_u128(input.schedule ^ 1));
        prop_assert!(
            WakeupJournalEntry::decode(&bytes, input.revision, input.command_id(), &other_schedule).is_err(),
            "codec.reject.identity"
        );
        Ok(())
    });
}

#[test]
fn generated_rejects_headers() {
    check_cases(|input| {
        for headers in [
            json!([["same", "first"], ["same", "second"]]),
            json!([["", "valid"]]),
            json!([["bad\rname", "valid"]]),
            json!([["bad\0name", "valid"]]),
            json!([["name", "bad\rvalue"]]),
            json!([["name", "bad\nvalue"]]),
            json!([["name", "bad\0value"]]),
        ] {
            let mut wire = input.wire();
            wire["events"][0]["headers"] = headers;
            input.reject(wire, "codec.reject.headers");
        }
        Ok(())
    });
}

#[test]
fn generated_rejects_guards_and_events() {
    check_cases(|input| {
        for guard in [json!("Any"), json!("StreamExists"), json!({"At": 0}), json!({"At": -1})] {
            let mut wire = input.wire();
            wire["guard"] = guard;
            input.reject(wire, "codec.reject.events");
        }
        let mut empty = input.wire();
        empty["events"] = json!([]);
        input.reject(empty, "codec.reject.events");
        for index in 0..input.events.len() {
            let mut event_id = input.wire();
            let original_id = Uuid::parse_str(
                event_id["events"][index]["id"]
                    .as_str()
                    .expect("encoded event ID is a string"),
            )
            .expect("encoded event ID is a UUID");
            event_id["events"][index]["id"] = json!(Uuid::from_u128(original_id.as_u128() ^ 1).to_string());
            input.reject(event_id, "codec.reject.events");
            let mut kind = input.wire();
            kind["events"][index]["type"] = json!("");
            input.reject(kind, "codec.reject.events");
        }
        let mut reordered = input.wire();
        if input.events.len() > 1 && reordered["events"][0]["id"] != reordered["events"][1]["id"] {
            reordered["events"]
                .as_array_mut()
                .expect("wire events are array")
                .swap(0, 1);
            input.reject(reordered, "codec.reject.events");
        }
        Ok(())
    });
}

#[test]
fn generated_rejects_confirmations() {
    check_cases(|mut input| {
        let mut zero = input.wire();
        zero["confirmed"] = json!(0);
        input.reject(zero, "codec.reject.confirmed");
        input.guard = Some(input.guard.unwrap_or(1));
        input.confirmed = None;
        let guard = input.guard.expect("guard assigned");
        for invalid in [1, guard] {
            let mut wire = input.wire();
            wire["confirmed"] = json!(invalid);
            input.reject(wire, "codec.reject.confirmed");
        }
        Ok(())
    });
}

#[test]
fn generated_rejects_malformed_schema() {
    check_cases(|input| {
        let wire = input.wire();
        let mut unknown = wire.clone();
        unknown["extra"] = json!(true);
        input.reject(unknown, "codec.reject.schema");
        let mut unknown_event = wire.clone();
        unknown_event["events"][0]["extra"] = json!(true);
        input.reject(unknown_event, "codec.reject.schema");
        for field in ["version", "command_id", "schedule_id", "guard", "events"] {
            let mut missing = wire.clone();
            missing.as_object_mut().expect("wire is object").remove(field);
            input.reject(missing, "codec.reject.schema");
        }
        for field in ["id", "type", "content", "headers"] {
            let mut missing = wire.clone();
            missing["events"][0]
                .as_object_mut()
                .expect("event is object")
                .remove(field);
            input.reject(missing, "codec.reject.schema");
        }
        for (pointer, wrong_type) in [
            ("/version", json!("1")),
            ("/command_id", json!(false)),
            ("/schedule_id", json!(0)),
            ("/guard", json!([])),
            ("/events", json!({})),
            ("/confirmed", json!("1")),
            ("/events/0/id", json!("invalid")),
            ("/events/0/type", json!(false)),
            ("/events/0/content", json!([256])),
            ("/events/0/headers", json!([["only-name"]])),
        ] {
            let mut malformed = wire.clone();
            *malformed.pointer_mut(pointer).expect("corruption field exists") = wrong_type;
            input.reject(malformed, "codec.reject.schema");
        }
        let bytes = serde_json::to_vec(&wire).expect("wire serializes");
        prop_assert!(
            matches!(
                input.decode(&bytes[..bytes.len() - 1], input.revision),
                Err(WakeupJournalError::InvalidRecord)
            ),
            "codec.reject.schema"
        );
        let mut trailing = bytes;
        trailing.extend_from_slice(b" {}");
        prop_assert!(
            matches!(
                input.decode(&trailing, input.revision),
                Err(WakeupJournalError::InvalidRecord)
            ),
            "codec.reject.schema"
        );
        Ok(())
    });
}
