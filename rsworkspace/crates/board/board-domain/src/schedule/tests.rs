use super::*;
use crate::board::Principal;

fn scheduled() -> ScheduleState {
    let channel: ChannelPath = "ops".parse().unwrap();
    let spec = ScheduleSpec {
        first_at_ms: 100,
        every_ms: NonZeroU64::new(10),
        times: None,
        until_ms: Some(110),
        target: ScheduleTarget::Post {
            channel: channel.clone(),
        },
        content: Default::default(),
        labels: Default::default(),
    };
    let owner = Owner {
        github: None,
        principal: Principal::Person("ada".to_owned().try_into().unwrap()),
        profile: None,
        delegated_cap: None,
        delegated_until: None,
    };
    ScheduleState::default()
        .evolve(&ScheduleEvent::Created {
            id: "schedule".into(),
            channel,
            spec: Box::new(spec),
            owner,
            vercel: None,
        })
        .unwrap()
}
#[test]
fn interval_includes_the_until_deadline_and_rejects_duplicate_completions() {
    let first = scheduled().evolve(&ScheduleEvent::Started { due_at_ms: 100 }).unwrap();
    assert_eq!(
        first.clone().evolve(&ScheduleEvent::Canceled),
        Err(ScheduleError::InFlight)
    );
    let next = first
        .evolve(&ScheduleEvent::Delivered {
            due_at_ms: 100,
            message_id: None,
        })
        .unwrap();
    assert_eq!(
        next.clone().evolve(&ScheduleEvent::Delivered {
            due_at_ms: 100,
            message_id: None
        }),
        Err(ScheduleError::Inactive)
    );
    let finished = next
        .evolve(&ScheduleEvent::Started { due_at_ms: 110 })
        .unwrap()
        .evolve(&ScheduleEvent::Delivered {
            due_at_ms: 110,
            message_id: None,
        })
        .unwrap()
        .0
        .unwrap();
    assert_eq!(finished.status, ScheduleStatus::Finished);
    assert_eq!(finished.delivered, 2);
}
#[test]
fn canceled_or_revoked_schedules_never_start_an_occurrence() {
    for terminal in [ScheduleEvent::Canceled, ScheduleEvent::AccessRevoked] {
        let state = scheduled().evolve(&terminal).unwrap();
        assert_eq!(
            state.evolve(&ScheduleEvent::Started { due_at_ms: 100 }),
            Err(ScheduleError::Inactive)
        );
    }
}
