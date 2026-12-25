use std::num::NonZeroU64;

use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    schedule::{ScheduleSpec, ScheduleTarget},
    thread::{Content, Labels},
};

use super::{DueOccurrence, Schedules, clock_ms};
use crate::{Store, access::Caller, test_support::Server};

const BOARD: &str = "brd_01jd0000000000000000000000";
const SCH: &str = "sch_01jd0000000000000000000002";

#[test]
fn alarms_armed_before_an_upgrade_stay_readable() -> Result<(), serde_json::Error> {
    let payload = DueOccurrence {
        board: "board-id".into(),
        schedule: "schedule-id".into(),
        due_at_ms: 123,
    };
    assert_eq!(
        serde_json::to_string(&payload)?,
        r#"{"board":"board-id","schedule":"schedule-id","due_at_ms":123}"#,
    );
    Ok(())
}

#[tokio::test]
async fn arming_an_occurrence_again_changes_nothing() -> anyhow::Result<()> {
    let server = Server::start().await;
    let store = Box::pin(Store::open(server.jetstream().await)).await?;
    let who = Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
    };
    let name = "Engineering".into();
    store.mutate_board(BOARD, &who, BoardAction::Create { name }).await?;
    let schedules = Box::pin(Schedules::open(&store)).await?;
    let due_at_ms = clock_ms()? + 3_600_000;
    let spec = ScheduleSpec {
        first_at_ms: due_at_ms,
        every_ms: NonZeroU64::new(60_000),
        times: None,
        until_ms: None,
        target: ScheduleTarget::Post {
            channel: "dev".parse().unwrap(),
        },
        content: Content {
            markdown: "Review build".into(),
            ..Default::default()
        },
        labels: Labels::new(),
    };
    let view = schedules.create(BOARD, SCH, &who, spec).await?;
    let alarms = async || {
        let bucket = &schedules.timers.schedules_bucket;
        trogon_scheduler::list_schedules(bucket, trogon_scheduler::ListSchedules)
            .await
            .map(|alarms| alarms.len())
    };

    // An occurrence nothing armed yet, armed by several at once.
    let mut next = view.clone();
    next.status = board_domain::schedule::ScheduleStatus::Pending {
        due_at_ms: due_at_ms + 60_000,
    };
    let armed = futures_util::future::join_all((0..8).map(|_| schedules.arm(BOARD, &next))).await;
    for result in armed {
        result?;
    }
    assert_eq!(alarms().await?, 2);

    // An occurrence that is settled already.
    schedules.retire(BOARD, SCH, due_at_ms).await?;
    schedules.arm(BOARD, &view).await?;
    assert_eq!(alarms().await?, 1);
    Ok(())
}
