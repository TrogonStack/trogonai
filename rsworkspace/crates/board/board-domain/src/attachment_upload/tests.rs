use super::*;
use trogon_decider::testing::TestCase;
use trogon_decider_runtime::SnapshotPayloadData;

const OBJECT: &str = "brd/direct/att/one";

fn ticket() -> UploadTicket {
    UploadTicket {
        attachment: Attachment {
            id: "att".into(),
            name: "report.txt".into(),
            content_type: "text/plain".into(),
            size: 4,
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

fn select(object_key: &str, now: u64) -> UploadCommand {
    command(UploadAction::Select {
        object_key: object_key.into(),
        now,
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
        .then([started(&ticket(), false)]);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false)])
        .when(command(UploadAction::Start(ticket())))
        .then_error(UploadError::AlreadyStarted);
}

#[test]
fn only_the_first_payload_is_selected() {
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false)])
        .when(select(OBJECT, 99))
        .then([selected(OBJECT)]);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false), selected(OBJECT)])
        .when(select("brd/direct/att/two", 99))
        .then_error(UploadError::AlreadyUploaded);
}

#[test]
fn an_expired_or_unknown_ticket_admits_no_payload() {
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false)])
        .when(select(OBJECT, 100))
        .then_error(UploadError::Expired);
    TestCase::<UploadCommand>::new()
        .given_no_history()
        .when(select(OBJECT, 0))
        .then_error(UploadError::Missing);
}

#[test]
fn finishing_publishes_only_the_selected_object_once() {
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false)])
        .when(finish(OBJECT))
        .then_error(UploadError::NotUploaded);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false), selected(OBJECT)])
        .when(finish(OBJECT))
        .then([finished(OBJECT)]);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false), selected(OBJECT)])
        .when(finish("brd/direct/att/two"))
        .then_error(UploadError::OtherObject);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false), selected(OBJECT), finished(OBJECT)])
        .when(finish(OBJECT))
        .then_error(UploadError::AlreadyFinished);
}

#[test]
fn an_import_replays_the_legacy_stage_once() {
    let import = |stage| {
        command(UploadAction::Import {
            ticket: ticket(),
            stage,
        })
    };
    TestCase::<UploadCommand>::new()
        .given_no_history()
        .when(import(UploadStage::Pending))
        .then([started(&ticket(), true)]);
    TestCase::<UploadCommand>::new()
        .given_no_history()
        .when(import(UploadStage::Uploaded(OBJECT.into())))
        .then([started(&ticket(), true), selected(OBJECT)]);
    TestCase::<UploadCommand>::new()
        .given_no_history()
        .when(import(UploadStage::Finished(OBJECT.into())))
        .then([started(&ticket(), true), selected(OBJECT), finished(OBJECT)]);
    TestCase::<UploadCommand>::new()
        .given([started(&ticket(), false)])
        .when(import(UploadStage::Pending))
        .then_error(UploadError::AlreadyStarted);
}

#[test]
fn every_stage_survives_a_snapshot() {
    let history = [started(&ticket(), false), selected(OBJECT), finished(OBJECT)];
    let stages = [
        None,
        Some(UploadStage::Pending),
        Some(UploadStage::Uploaded(OBJECT.into())),
        Some(UploadStage::Finished(OBJECT.into())),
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
    }
}
