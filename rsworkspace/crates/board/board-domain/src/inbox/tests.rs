use super::*;
use trogon_decider::DecisionError;
use trogon_decider_testing::evaluate_decision;

fn owner() -> InboxOwner {
    InboxOwner {
        principal: Principal::Person("alice".to_owned().try_into().unwrap()),
        profile: None,
        actor: "alice".into(),
    }
}

fn context(source: &str, cursor: &str) -> ReasonContext {
    ReasonContext {
        source_id: source.into(),
        actor: "bob".into(),
        comment_id: Some("msg_1".into()),
        cursor: cursor.into(),
        preview: "Please review this".into(),
        occurred_at_ms: 10,
    }
}

fn observe(source: &str, cursor: &str) -> ObserveInbox {
    ObserveInbox::try_from(observation(source, cursor)).unwrap()
}

fn observation(source: &str, cursor: &str) -> InboxObservation {
    InboxObservation {
        owner: owner(),
        issue_id: "iss_1".into(),
        source_key: source.into(),
        assignees: None,
        mention_origin: Some("msg_1".into()),
        mentioned: true,
        subscribed: true,
        review: None,
        context: context(source, cursor),
    }
}

fn apply<C>(state: InboxState, command: &C) -> InboxState
where
    C: Decider<State = InboxState, Event = v1::InboxEvent>,
    C::DecideError: std::fmt::Debug,
{
    evaluate_decision(state, command).unwrap().0
}

#[test]
fn inbox_construction_and_replay_reject_the_same_invalid_inputs() {
    for (issue, source) in [("", "event-1"), ("iss_1", "")] {
        let mut input = observation(source, "cursor");
        input.issue_id = issue.into();
        let event = attention_event(&input, 0, vec![], false, ("", 0, false));
        let error = InboxError::Invalid("inbox observation");
        assert_eq!(ObserveInbox::try_from(input), Err(error.clone()));
        assert_eq!(InboxState::default().evolve(&event), Err(error));
    }
    for (id, at) in [(" ", 10), ("r", 0)] {
        let error = InboxError::Invalid("inbox reminder");
        assert_eq!(ScheduleInboxReminder::new("iss_1", id, at), Err(error.clone()));
        let event = reminder_scheduled_event("iss_1", id, at);
        assert_eq!(InboxState::default().evolve(&event), Err(error));
    }
    let error = InboxError::Invalid("inbox scan cursor");
    assert_eq!(AdvanceInboxScan::new(None, ""), Err(error.clone()));
    assert_eq!(InboxState::default().evolve(&scan_event("")), Err(error));
}

#[test]
fn replay_rejects_unread_attention_without_a_decodable_reason() {
    let observed = event(InboxEventCase::AttentionObserved(Box::new(
        v1::InboxAttentionObserved {
            issue_id: "iss_1".into(),
            source_key: "event-1".into(),
            revision: 1,
            reasons: vec![v1::InboxReason {
                kind: "unknown".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
    )));
    assert_eq!(
        InboxState::default().evolve(&observed),
        Err(InboxError::Invalid("inbox reason"))
    );

    let state = InboxState::default()
        .evolve(&reminder_scheduled_event("iss_1", "r", 1))
        .unwrap();
    let surfaced = event(InboxEventCase::ReminderSurfaced(Box::new(v1::InboxReminderSurfaced {
        issue_id: "iss_1".into(),
        reminder_id: "r".into(),
        revision: 1,
        reason: Default::default(),
    })));
    assert_eq!(state.evolve(&surfaced), Err(InboxError::Invalid("inbox reason")));
}

#[test]
fn scan_advance_requires_the_matching_predecessor_without_ordering_opaque_tokens() {
    let state = apply(
        InboxState::default(),
        &AdvanceInboxScan::new(None, "zzz-opaque").unwrap(),
    );
    assert_eq!(state.cursor.as_deref(), Some("zzz-opaque"));

    // The successor is deliberately lexicographically smaller. Opaque cursors
    // are compared by predecessor identity, never by their string order.
    let state = apply(state, &AdvanceInboxScan::new(Some("zzz-opaque"), "aaa-opaque").unwrap());
    assert_eq!(state.cursor.as_deref(), Some("aaa-opaque"));

    let stale = AdvanceInboxScan::new(Some("zzz-opaque"), "mmm-opaque").unwrap();
    assert!(matches!(
        evaluate_decision(state, &stale),
        Err(DecisionError::Rejected(InboxError::ScanConflict))
    ));
}

#[test]
fn stale_scan_observations_cannot_replay_old_attention() {
    let state = apply(InboxState::default(), &AdvanceInboxScan::new(None, "scan-1").unwrap());
    let state = apply(
        state,
        &ObserveScannedInbox {
            expected_cursor: Some("scan-1"),
            observation: observe("event-1", "cursor-1"),
        },
    );
    assert_eq!(state.items["iss_1"].revision, 1);

    let state = apply(state, &AdvanceInboxScan::new(Some("scan-1"), "scan-2").unwrap());
    assert_eq!(state.items["iss_1"].revision, 1);
    let stale = ObserveScannedInbox {
        expected_cursor: Some("scan-1"),
        observation: observe("event-2", "cursor-2"),
    };
    assert!(matches!(
        evaluate_decision(state, &stale),
        Err(DecisionError::Rejected(InboxError::ScanConflict))
    ));
}

#[test]
fn mention_and_subscription_share_one_item_and_one_revision() {
    let state = apply(InboxState::default(), &observe("event-1", "cursor-1"));
    let item = &state.items["iss_1"];
    assert_eq!(item.revision, 1);
    assert!(item.unread);
    assert_eq!(item.reasons.len(), 2);
    assert!(item.reasons.contains_key("mention"));
    assert!(item.reasons.contains_key("subscription"));
    assert_eq!(state.unread_count_at(20), 1);
}

#[test]
fn repeated_source_delivery_is_deduplicated() {
    let first = apply(InboxState::default(), &observe("event-1", "cursor-1"));
    let command = observe("event-1", "cursor-1");
    assert!(matches!(
        evaluate_decision(first, &command),
        Err(DecisionError::Rejected(InboxError::AlreadyObserved))
    ));
}

#[test]
fn acknowledgement_through_eight_leaves_nine_unread() {
    let mut state = InboxState::default();
    for revision in 1..=9 {
        state = apply(
            state,
            &observe(&format!("event-{revision}"), &format!("cursor-{revision}")),
        );
    }
    state = apply(
        state,
        &AcknowledgeInbox {
            issue_id: "iss_1".into(),
            through_revision: Some(8),
            if_revision: None,
        },
    );
    let item = &state.items["iss_1"];
    assert!(item.unread);
    assert_eq!(item.revision, 9);
    assert_eq!(
        item.reasons.values().map(|reason| reason.revision).collect::<Vec<_>>(),
        [9]
    );
}

#[test]
fn only_a_new_direct_mention_wakes_a_snoozed_item() {
    let mut state = apply(InboxState::default(), &observe("event-1", "cursor-1"));
    state = apply(
        state,
        &SnoozeInbox {
            issue_id: "iss_1".into(),
            until_ms: 100,
            if_revision: None,
        },
    );
    let mut ordinary = observation("event-2", "cursor-2");
    ordinary.mentioned = false;
    state = apply(state, &ObserveInbox::try_from(ordinary).unwrap());
    assert!(state.items["iss_1"].snoozed_at(50));
    assert_eq!(state.unread_count_at(50), 0);
    state = apply(state, &observe("event-3", "cursor-3"));
    assert_eq!(state.items["iss_1"].snooze_until_ms, None);
    assert_eq!(state.unread_count_at(50), 1);
}

#[test]
fn dismissal_waits_for_new_activity() {
    let mut state = apply(InboxState::default(), &observe("event-1", "cursor-1"));
    state = apply(
        state,
        &DismissInbox {
            issue_id: "iss_1".into(),
            through_revision: Some(1),
            if_revision: Some(1),
        },
    );
    assert_eq!(state.unread_count_at(20), 0);
    state = apply(state, &observe("event-2", "cursor-2"));
    assert!(state.items["iss_1"].unread);
    assert!(!state.items["iss_1"].dismissed);
    assert_eq!(state.unread_count_at(20), 1);
}

#[test]
fn retracted_review_revision_cannot_be_resurrected_by_a_stale_observation() {
    let owner = owner();
    let observation = |source_key: &str, revision: u64| {
        ObserveInbox::try_from(InboxObservation {
            owner: owner.clone(),
            issue_id: "iss_1".into(),
            source_key: source_key.into(),
            assignees: None,
            mention_origin: None,
            mentioned: false,
            subscribed: false,
            review: Some(ReviewObservation {
                source_id: "triage:tre_1".into(),
                revision,
                active: true,
                recipient_actor: owner.actor.clone(),
                context: ReasonContext {
                    source_id: "triage:tre_1".into(),
                    actor: "owner".into(),
                    comment_id: None,
                    cursor: String::new(),
                    preview: "Review requested".into(),
                    occurred_at_ms: 10,
                },
            }),
            context: context("triage:tre_1", "cursor"),
        })
        .unwrap()
    };
    let mut state = apply(InboxState::default(), &observation("review-4", 4));
    assert!(state.items["iss_1"].reasons.contains_key("review:triage:tre_1"));

    state = apply(
        state,
        &RetractInboxReview {
            issue_id: "iss_1".into(),
            source_id: "triage:tre_1".into(),
            revision: 4,
        },
    );
    assert!(!state.items["iss_1"].reasons.contains_key("review:triage:tre_1"));
    assert_eq!(state.items["iss_1"].review_revisions.get("triage:tre_1"), Some(&4));

    let retry = RetractInboxReview {
        issue_id: "iss_1".into(),
        source_id: "triage:tre_1".into(),
        revision: 4,
    };
    assert!(matches!(
        evaluate_decision(state.clone(), &retry),
        Err(DecisionError::Rejected(InboxError::NoAttention))
    ));

    let stale = observation("review-4-replay", 4);
    assert!(matches!(
        evaluate_decision(state.clone(), &stale),
        Err(DecisionError::Rejected(InboxError::NoAttention))
    ));

    state = apply(state, &observation("review-5", 5));
    assert!(matches!(
        evaluate_decision(state.clone(), &retry),
        Err(DecisionError::Rejected(InboxError::NoAttention))
    ));
    assert!(state.items["iss_1"].reasons.contains_key("review:triage:tre_1"));
    assert_eq!(state.items["iss_1"].review_revisions.get("triage:tre_1"), Some(&5));
}

#[test]
fn reminder_surfaces_once_after_its_due_time() {
    let mut state = InboxState::default();
    state = apply(state, &ScheduleInboxReminder::new("iss_1", "reminder-1", 50).unwrap());
    assert_eq!(state.unread_count_at(49), 0);
    state = apply(
        state,
        &SurfaceInboxReminder {
            issue_id: "iss_1".into(),
            reminder_id: "reminder-1".into(),
            now_ms: 50,
        },
    );
    assert_eq!(state.unread_count_at(50), 1);
    assert_eq!(
        state.items["iss_1"].reasons["reminder:reminder-1"].kind,
        InboxReasonKind::Reminder
    );
    let retry = SurfaceInboxReminder {
        issue_id: "iss_1".into(),
        reminder_id: "reminder-1".into(),
        now_ms: 60,
    };
    assert!(matches!(
        evaluate_decision(state, &retry),
        Err(DecisionError::Rejected(InboxError::ReminderMissing))
    ));
}
