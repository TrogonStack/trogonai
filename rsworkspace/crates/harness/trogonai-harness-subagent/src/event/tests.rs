use super::*;

#[test]
fn an_event_carries_what_happened_and_which_child_it_happened_to() {
    let event = Event {
        sequence: 3,
        revision: 9,
        id: OperationId::new("e3").expect("an id is text"),
        timestamp_ms: UnixMillis::new(1),
        kind: EventKind::LifecycleChanged {
            previous: State::Running,
            current: State::Idle,
        },
    };
    assert_eq!(
        event.kind,
        EventKind::LifecycleChanged {
            previous: State::Running,
            current: State::Idle,
        }
    );
    assert_eq!(event.sequence, 3);
}

#[test]
fn a_milestone_says_who_got_there_and_who_is_being_told() {
    let kind = EventKind::MilestoneEmitted {
        operation_id: OperationId::new("op-1").expect("an id is text"),
        source_child_id: SessionId::new("child-1").expect("an id is a name"),
        target_parent_id: SessionId::new("root").expect("an id is a name"),
        work_item_id: OperationId::new("w1").expect("an id is text"),
        name: SubagentName::new("half").expect("a name is a name"),
    };
    let EventKind::MilestoneEmitted {
        source_child_id,
        target_parent_id,
        ..
    } = kind
    else {
        unreachable!("that is the variant it was built as")
    };
    assert_eq!(source_child_id.as_str(), "child-1");
    assert_eq!(target_parent_id.as_str(), "root");
}
