#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    schedule::{ScheduleSpec, ScheduleTarget},
    thread::{Content, Labels},
};
use board_runtime::{Store, access::Caller, schedules::Schedules};

const BOARD: &str = "brd_01jd0000000000000000000a01";
const SCHEDULE: &str = "sch_01jd0000000000000000000a02";

fn caller() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [
                Permission::Read,
                Permission::Post,
                Permission::Label,
                Permission::Manage,
            ]
            .into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
    }
}

#[tokio::test]
async fn resubmitting_an_attached_schedule_reuses_the_stored_definition() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Box::pin(Store::open(server.jetstream().await)).await?;
    let who = caller();
    store
        .mutate_board(
            BOARD,
            &who,
            BoardAction::Create {
                name: "Scheduling".into(),
            },
        )
        .await?;
    let attachment = store
        .upload_attachment(BOARD, &who, Some("note.txt"), Some("text/plain"), b"note")
        .await?;
    let spec = ScheduleSpec {
        first_at_ms: 4_000_000_000_000,
        every_ms: None,
        times: None,
        until_ms: None,
        target: ScheduleTarget::Post {
            channel: "dev".parse()?,
        },
        content: Content::default(),
        labels: Labels::new(),
    };
    let schedules = Box::pin(Schedules::open(&store)).await?;

    let malformed = SCHEDULE.replacen("sch_", "sch-", 1);
    let error = schedules
        .create(BOARD, &malformed, &who, spec.clone())
        .await
        .unwrap_err();
    assert!(error.is::<board_runtime::InvalidRequest>());

    schedules
        .create_with_attachments(BOARD, SCHEDULE, &who, spec.clone(), vec![attachment.id.clone()])
        .await?;
    let retried = schedules
        .create_with_attachments(BOARD, SCHEDULE, &who, spec, vec![attachment.id.clone()])
        .await?;

    assert_eq!(retried.spec.content.attachments.len(), 1);
    assert_eq!(retried.spec.content.attachments[0].id, attachment.id);
    Ok(())
}
