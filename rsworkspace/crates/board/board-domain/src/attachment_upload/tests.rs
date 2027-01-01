use super::*;
use trogon_decider_runtime::SnapshotPayloadData;
use trogon_decider_testing::{TestCase, terminal_outcome};

const OBJECT: &str = "brd/direct/att/one";

fn ticket() -> UploadTicket {
    UploadTicket {
        attachment: Attachment {
            id: "att".into(),
            name: "report.txt".into(),
            content_type: "text/plain".into(),
            size: 4,
            ..Default::default()
        },
        uploader: Principal::Person("owner".to_owned().try_into().unwrap()),
        proof: [7; 32],
        expires_at: 100,
    }
}

fn command(action: UploadAction) -> UploadCommand {
    UploadCommand {
        key: "k1".into(),
        action,
    }
}

fn select(object_key: &str) -> UploadCommand {
    command(UploadAction::Select {
        object_key: object_key.into(),
    })
}

fn finish(object_key: &str) -> UploadCommand {
    command(UploadAction::Finish {
        object_key: object_key.into(),
    })
}

#[test]
fn a_fresh_ticket_starts_the_upload() {
    TestCase::<UploadCommand>::new()
        .given_no_history()
        .when(command(UploadAction::Start(ticket())))
        .then([started(&ticket())]);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket())])
        .when(command(UploadAction::Start(ticket())))
        .then_error(UploadError::AlreadyStarted);
}

#[test]
fn only_the_first_payload_is_selected() {
    TestCase::<UploadCommand>::new()
        .given([started(&ticket())])
        .when(select(OBJECT))
        .then([selected(OBJECT)]);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket()), selected(OBJECT)])
        .when(select("brd/direct/att/two"))
        .then_error(UploadError::AlreadyUploaded);
}

#[test]
fn an_unknown_ticket_admits_no_payload() {
    TestCase::<UploadCommand>::new()
        .given_no_history()
        .when(select(OBJECT))
        .then_error(UploadError::Missing);
}

#[test]
fn finishing_requires_the_selected_object() {
    TestCase::<UploadCommand>::new()
        .given([started(&ticket())])
        .when(finish(OBJECT))
        .then_error(UploadError::NotUploaded);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket()), selected(OBJECT)])
        .when(finish(OBJECT))
        .then([finished(OBJECT)]);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket()), selected(OBJECT)])
        .when(finish("brd/direct/att/two"))
        .then_error(UploadError::OtherObject);
}

#[test]
fn every_command_after_finish_receives_the_published_object() {
    let other = "brd/direct/att/two";
    for next in [
        command(UploadAction::Start(ticket())),
        select(other),
        finish(OBJECT),
        finish(other),
    ] {
        TestCase::<UploadCommand>::new()
            .given([started(&ticket()), selected(OBJECT), finished(OBJECT)])
            .when(next)
            .then_terminal(AttachmentUploadOutcome {
                object_key: OBJECT.into(),
            });
    }
}

#[test]
fn every_stage_survives_a_snapshot() {
    let history = [started(&ticket()), selected(OBJECT), finished(OBJECT)];
    let stages = [
        None,
        Some(UploadStage::Pending),
        Some(UploadStage::Uploaded(OBJECT.into())),
        Some(UploadStage::Finished(AttachmentUploadOutcome {
            object_key: OBJECT.into(),
        })),
    ];
    for (applied, stage) in stages.iter().enumerate() {
        let state = history[..applied]
            .iter()
            .try_fold(UploadState::default(), |state, event| state.evolve(event))
            .unwrap();
        assert_eq!(state.stage(), stage.as_ref());
        let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
        let decoded = <UploadState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
        assert_eq!(decoded, state);
        assert_eq!(
            terminal_outcome(&decoded)
                .as_ref()
                .map(|outcome| outcome.object_key.as_str()),
            (applied == history.len()).then_some(OBJECT)
        );
    }
}
