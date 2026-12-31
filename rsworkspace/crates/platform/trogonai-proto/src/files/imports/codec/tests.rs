use buffa::{EnumValue, Message, MessageField, MessageName};
use trogon_decider_runtime::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType};

use crate::files::imports::{FileImportEventCase, FileImportEventPayloadError, state_v1alpha1, v1alpha1};
use crate::files::types_v1alpha1;

const FILE_IMPORT_ID: &str = "00000000-0000-5000-8000-000000000001";

fn file_import_id() -> MessageField<types_v1alpha1::FileImportId, buffa::Inline<types_v1alpha1::FileImportId>> {
    MessageField::some(types_v1alpha1::FileImportId {
        value: FILE_IMPORT_ID.into(),
    })
}

fn requester_ref() -> MessageField<types_v1alpha1::RequesterRef, buffa::Inline<types_v1alpha1::RequesterRef>> {
    MessageField::some(types_v1alpha1::RequesterRef {
        value: "board-1/attachment-1".into(),
    })
}

fn assert_roundtrip<Payload>(inner: Payload)
where
    Payload: Message + MessageName + Clone,
    FileImportEventCase: From<Payload>,
{
    let expected_bytes = inner.encode_to_vec();
    let event = v1alpha1::FileImportEvent {
        event: Some(inner.into()),
    };

    let encoded = EventEncode::encode(&event).unwrap();
    assert_eq!(encoded, expected_bytes);
    assert_eq!(event.event_type().unwrap(), Payload::FULL_NAME);
    let decoded = <v1alpha1::FileImportEvent as EventDecode>::decode(EventData::new(Payload::FULL_NAME, &encoded))
        .unwrap()
        .into_decoded()
        .unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn every_file_import_event_roundtrips_through_public_codec() {
    assert_roundtrip(v1alpha1::FileImportRequested {
        file_import_id: file_import_id(),
        provider_ref: MessageField::some(types_v1alpha1::ProviderFileRef {
            kind: Some(
                types_v1alpha1::SlackFileRef {
                    team_id: "T1".into(),
                    file_id: "F1".into(),
                    ..Default::default()
                }
                .into(),
            ),
        }),
        requester_ref: requester_ref(),
        max_bytes: 8 * 1024 * 1024,
        ..Default::default()
    });
    assert_roundtrip(v1alpha1::FileImportShared {
        file_import_id: file_import_id(),
        requester_ref: requester_ref(),
    });
    assert_roundtrip(v1alpha1::FileImportConnectionChanged {
        file_import_id: file_import_id(),
        requester_ref: requester_ref(),
        ..Default::default()
    });
    assert_roundtrip(v1alpha1::FileImportAttemptStarted {
        file_import_id: file_import_id(),
        attempt: 1,
        started_at: MessageField::some(buffa_types::google::protobuf::Timestamp::from_unix(10, 0)),
        attempt_deadline: MessageField::some(buffa_types::google::protobuf::Timestamp::from_unix(20, 0)),
    });
    assert_roundtrip(v1alpha1::FileStored {
        file_import_id: file_import_id(),
        attempt: 1,
        size: 3,
        ..Default::default()
    });
    assert_roundtrip(v1alpha1::FileFetchFailed {
        file_import_id: file_import_id(),
        attempt: 2,
        reason: EnumValue::from(types_v1alpha1::FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND),
        ..Default::default()
    });
    assert_roundtrip(v1alpha1::FileImportRetried {
        file_import_id: file_import_id(),
        requester_ref: requester_ref(),
        attempt: 2,
    });
}

#[test]
fn unknown_event_type_is_skipped() {
    let outcome = <v1alpha1::FileImportEvent as EventDecode>::decode(EventData::new(
        "trogonai.files.imports.v1alpha1.Unknown",
        &[],
    ))
    .unwrap();
    assert!(matches!(outcome, EventDecodeOutcome::Skipped));
}

#[test]
fn event_without_a_case_cannot_be_encoded() {
    let event = v1alpha1::FileImportEvent { event: None };
    assert!(matches!(
        EventEncode::encode(&event),
        Err(FileImportEventPayloadError::MissingEvent)
    ));
}

#[test]
fn state_snapshot_roundtrips_under_its_full_name() {
    let state = state_v1alpha1::State {
        file_import_id: file_import_id(),
        max_bytes: Some(8 * 1024 * 1024),
        requesters: vec![types_v1alpha1::RequesterRef {
            value: "board-1/attachment-1".into(),
        }],
        attempts: vec![state_v1alpha1::Attempt {
            number: 1,
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_eq!(
        state_v1alpha1::State::snapshot_type().unwrap().as_str(),
        "trogonai.files.imports.state.v1alpha1.State"
    );
    let payload = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded = <state_v1alpha1::State as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&payload)).unwrap();
    assert_eq!(decoded, state);
}
