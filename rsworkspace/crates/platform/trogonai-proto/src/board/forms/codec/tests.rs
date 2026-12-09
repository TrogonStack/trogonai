use buffa::MessageField;
use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;
use crate::board::v1 as board_v1;

fn channel() -> board_v1::ChannelPath {
    board_v1::ChannelPath { value: "ops".into() }
}

fn question() -> v1::FormElement {
    v1::FormElement {
        element: Some(v1::__buffa::oneof::form_element::Element::Question(Box::new(
            v1::FormQuestion {
                id: "severity".into(),
                label: "Severity".into(),
                description: "How bad".into(),
                required: true,
                input: MessageField::some(v1::FormInput {
                    input: Some(v1::__buffa::oneof::form_input::Input::MultiSelect(Box::new(
                        v1::MultiSelectInput {
                            options: vec!["low".into(), "high".into()],
                            required_options: vec!["low".into()],
                        },
                    ))),
                }),
                default_answer: MessageField::some(v1::FormAnswer {
                    answer: Some(v1::__buffa::oneof::form_answer::Answer::Uploads(Box::new(
                        v1::Uploads {
                            files: vec![v1::Upload {
                                name: "log.txt".into(),
                                content: b"trace".to_vec(),
                            }],
                        },
                    ))),
                }),
            },
        ))),
    }
}

fn form(revision: u64) -> v1::IssueForm {
    v1::IssueForm {
        id: "bug".into(),
        revision,
        name: "Bug".into(),
        description: "Report a bug".into(),
        channel: MessageField::some(channel()),
        default_title: "Bug: ".into(),
        body: "Body".into(),
        labels: vec!["bug".into()],
        assignees: vec!["alice".into()],
        issue_type: Some("problem".into()),
        milestone: None,
        elements: vec![
            v1::FormElement {
                element: Some(v1::__buffa::oneof::form_element::Element::Instructions(
                    "Read first".into(),
                )),
            },
            question(),
        ],
    }
}

fn round_trip(event: &v1::IssueFormEvent) -> v1::IssueFormEvent {
    let encoded = EventEncode::encode(event).unwrap();
    <v1::IssueFormEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
        .unwrap()
        .into_decoded()
        .unwrap()
}

#[test]
fn every_event_case_round_trips_with_public_kind_and_protobuf_type() {
    let cases = [
        (
            IssueFormEventCase::Saved(Box::new(v1::IssueFormSaved {
                form: MessageField::some(form(1)),
            })),
            "issue_form.saved",
            <v1::IssueFormSaved as buffa::MessageName>::FULL_NAME,
        ),
        (
            IssueFormEventCase::Deleted(Box::new(v1::IssueFormDeleted { revision: 2 })),
            "issue_form.deleted",
            <v1::IssueFormDeleted as buffa::MessageName>::FULL_NAME,
        ),
        (
            IssueFormEventCase::Imported(Box::new(v1::IssueFormImported {
                revision: 2,
                channel: MessageField::some(channel()),
                form: MessageField::some(form(2)),
                archived: vec![form(1)],
            })),
            "issue_form.imported",
            <v1::IssueFormImported as buffa::MessageName>::FULL_NAME,
        ),
    ];
    for (case, kind, full_name) in cases {
        let event = v1::IssueFormEvent { event: Some(case) };
        assert_eq!(event.kind(), kind);
        assert_eq!(event.event_type().unwrap(), full_name);
        assert_eq!(round_trip(&event), event);
    }
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::IssueFormEvent::default();

    assert_eq!(event.kind(), "");
    assert!(matches!(
        EventEncode::encode(&event),
        Err(IssueFormEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(IssueFormEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::IssueFormEvent as EventDecode>::decode(EventData::new("trogonai.board.forms.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::IssueFormEvent as EventDecode>::decode(EventData::new(
            <v1::IssueFormSaved as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(IssueFormEventPayloadError::Decode(_))
    ));
}

fn state() -> state_v1::IssueFormStateSnapshot {
    state_v1::IssueFormStateSnapshot {
        revision: 2,
        channel: MessageField::some(channel()),
        form: MessageField::some(form(2)),
        archived: vec![form(1)],
    }
}

#[test]
fn state_snapshot_round_trips_all_values() {
    let state = state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::IssueFormStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::IssueFormStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::IssueFormStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(
        <state_v1::IssueFormStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err()
    );
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let encoded = EncodedSnapshot::new(
        "trogonai.board.forms.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state().encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::IssueFormStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
