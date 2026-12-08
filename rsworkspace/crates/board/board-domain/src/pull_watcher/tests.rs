use std::collections::BTreeMap;

use serde_json::json;
use trogon_decider::{Evolve, evaluate_decision, testing::TestCase};
use trogon_decider_runtime::{EventDecode, EventEncode, EventType};

use super::constants::MAX_TRIES;
use super::*;
use crate::board::Principal;

fn command(action: PullWatcherAction) -> PullWatcherCommand {
    PullWatcherCommand {
        subject: "trogonai.board.v1.pull_watchers.board.owner".to_owned(),
        action,
    }
}

fn owner() -> Principal {
    Principal::Person("ada".to_owned().try_into().unwrap())
}

fn register(after: u64, sync: Vec<SyncRegistration>) -> PullWatcherCommand {
    command(PullWatcherAction::Register(Box::new(RegisterWatcher {
        owner: owner(),
        workflow_repository_id: None,
        wake: None,
        watch: BTreeMap::from([("review".to_owned(), "tail".to_owned())]),
        sync,
        after,
        hash: "hash".to_owned(),
    })))
}

fn sync() -> Vec<SyncRegistration> {
    vec![SyncRegistration {
        key: "slack".to_owned(),
        platform: "slack".to_owned(),
    }]
}

fn pending(id: &str, position: u64, thread: &str) -> Pending {
    Pending {
        id: id.to_owned(),
        source: MatchSource {
            position,
            watcher: "review".to_owned(),
            thread: thread.to_owned(),
        },
        attempts: 0,
        lease: None,
        retry_at_ms: None,
    }
}

fn inbox(id: &str, thread: &str) -> InboxEvent {
    InboxEvent {
        id: id.to_owned(),
        key: "slack".to_owned(),
        channel: "slack:c".to_owned(),
        thread: thread.to_owned(),
        event: json!({"channel": "slack:c", "thread": thread, "n": 1.5}),
        raw_json: Some("{}".to_owned()),
        received_at_ms: 7,
    }
}

fn run(state: PullWatcherState, command: &PullWatcherCommand) -> (PullWatcherState, PullWatcherEvent) {
    let (state, events) = evaluate_decision(state, command).unwrap();
    (state, events.into_vec().remove(0))
}

fn scanned(state: PullWatcherState, matches: Vec<Pending>, through: u64) -> PullWatcherState {
    let after = state.after();
    run(
        state,
        &command(PullWatcherAction::Advance {
            after,
            through,
            matches,
        }),
    )
    .0
}

fn tokens(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn claim(limit: usize, visibility: &[(&str, bool)], tokens: Vec<String>) -> PullWatcherCommand {
    command(PullWatcherAction::Claim {
        now: 10,
        limit,
        visibility: visibility
            .iter()
            .map(|(id, visible)| ((*id).to_owned(), *visible))
            .collect(),
        tokens,
    })
}

#[test]
fn registering_the_same_definition_twice_is_unchanged() {
    let (state, registered) = run(PullWatcherState::default(), &register(4, Vec::new()));
    assert_eq!(state.after(), 4);
    TestCase::<PullWatcherCommand>::new()
        .given([registered])
        .when(register(9, Vec::new()))
        .then_error(PullWatcherDecideError::Unchanged(Box::new(
            state.registration().unwrap().clone(),
        )));
}

#[test]
fn changed_registration_activates_no_earlier_than_the_checkpoint() {
    let (state, _) = run(PullWatcherState::default(), &register(4, Vec::new()));
    let state = scanned(state, Vec::new(), 20);
    let (state, _) = run(state, &register(9, sync()));
    let registration = state.registration().unwrap();
    assert_eq!(registration.activation, 20);
    assert!(registration.accepts_sync("slack", 21));
    assert!(!registration.accepts_sync("slack", 20));
}

#[test]
fn advance_rejects_a_moved_checkpoint_and_out_of_range_matches() {
    TestCase::<PullWatcherCommand>::new()
        .given_no_history()
        .when(command(PullWatcherAction::Advance {
            after: 0,
            through: 1,
            matches: Vec::new(),
        }))
        .then_error(PullWatcherDecideError::NoRegistration);

    let (_, registered) = run(PullWatcherState::default(), &register(4, Vec::new()));
    TestCase::<PullWatcherCommand>::new()
        .given([registered.clone()])
        .when(command(PullWatcherAction::Advance {
            after: 3,
            through: 9,
            matches: Vec::new(),
        }))
        .then_error(PullWatcherDecideError::Stale);
    TestCase::<PullWatcherCommand>::new()
        .given([registered])
        .when(command(PullWatcherAction::Advance {
            after: 4,
            through: 9,
            matches: vec![pending("m", 10, "t")],
        }))
        .then_error(PullWatcherDecideError::InvalidAdvance);
}

#[test]
fn claim_leases_one_head_per_lane_up_to_the_limit() {
    let (state, _) = run(PullWatcherState::default(), &register(0, Vec::new()));
    let state = scanned(
        state,
        vec![
            pending("a", 1, "t1"),
            pending("b", 2, "t1"),
            pending("c", 3, "t2"),
            pending("d", 4, "t3"),
        ],
        5,
    );
    let (state, _) = run(
        state,
        &claim(1, &[("a", true), ("c", true), ("d", true)], tokens(&["k1", "k2"])),
    );
    assert_eq!(state.pending("a").unwrap().lease.as_ref().unwrap().key, "k1");
    assert!(state.pending("c").unwrap().lease.is_none());
    assert!(state.heads(10).iter().all(|head| head.id != "a" && head.id != "b"));

    let (state, _) = run(state, &claim(5, &[("c", false), ("d", true)], tokens(&["k3"])));
    assert!(state.pending("c").is_none());
    assert_eq!(state.pending("d").unwrap().lease.as_ref().unwrap().key, "k3");

    TestCase::<PullWatcherCommand>::new()
        .given_state(state)
        .when(claim(5, &[], tokens(&["k4"])))
        .then_error(PullWatcherDecideError::NoChanges);
}

#[test]
fn ack_requires_the_lease_and_backs_off_retries_until_exhausted() {
    let (state, _) = run(PullWatcherState::default(), &register(0, Vec::new()));
    let state = scanned(state, vec![pending("a", 1, "t")], 2);
    let (mut state, _) = run(state, &claim(1, &[("a", true)], tokens(&["k1"])));

    TestCase::<PullWatcherCommand>::new()
        .given_state(state.clone())
        .when(command(PullWatcherAction::Ack {
            id: "a".to_owned(),
            token: "other".to_owned(),
            retry: true,
            now: 10,
        }))
        .then_error(PullWatcherDecideError::StaleLease);

    let mut now = 10;
    for attempt in 1..MAX_TRIES {
        (state, _) = run(
            state,
            &command(PullWatcherAction::Ack {
                id: "a".to_owned(),
                token: format!("k{attempt}"),
                retry: true,
                now,
            }),
        );
        let item = state.pending("a").unwrap();
        let delay = (1_000u64 << (attempt - 1)).min(30_000);
        assert_eq!(item.retry_at_ms, Some(now + delay));
        now += delay;
        (state, _) = run(
            state,
            &command(PullWatcherAction::Claim {
                now,
                limit: 1,
                visibility: BTreeMap::from([("a".to_owned(), true)]),
                tokens: vec![format!("k{}", attempt + 1)],
            }),
        );
    }
    (state, _) = run(
        state,
        &command(PullWatcherAction::Ack {
            id: "a".to_owned(),
            token: format!("k{MAX_TRIES}"),
            retry: true,
            now,
        }),
    );
    assert!(state.pending("a").is_none());
}

#[test]
fn reserve_wake_requires_a_due_wake_target() {
    let (_, registered) = run(PullWatcherState::default(), &register(0, Vec::new()));
    TestCase::<PullWatcherCommand>::new()
        .given([registered])
        .when(command(PullWatcherAction::ReserveWake { now: 10 }))
        .then_error(PullWatcherDecideError::NotDue);
}

#[test]
fn push_inbox_deduplicates_within_the_batch_and_against_history() {
    TestCase::<PullWatcherCommand>::new()
        .given_no_history()
        .when(command(PullWatcherAction::PushInbox {
            key: "slack".to_owned(),
            events: vec![inbox("e1", "slack:t")],
        }))
        .then_error(PullWatcherDecideError::NoRegistration);

    let (state, _) = run(PullWatcherState::default(), &register(0, sync()));
    let push = |events| {
        command(PullWatcherAction::PushInbox {
            key: "slack".to_owned(),
            events,
        })
    };
    let (state, event) = run(
        state,
        &push(vec![
            inbox("e1", "slack:t"),
            inbox("e1", "slack:t"),
            inbox("e2", "slack:t"),
        ]),
    );
    let Some(v1::__buffa::oneof::pull_watcher_event::Event::InboxReceived(received)) = event.event.as_ref() else {
        panic!("expected received inbox events");
    };
    assert_eq!(received.events.len(), 2);
    assert_eq!(state.inbox_history().len(), 2);
    assert_eq!(state.inbox_event("slack", "e1").unwrap(), &inbox("e1", "slack:t"));

    TestCase::<PullWatcherCommand>::new()
        .given_state(state)
        .when(push(vec![inbox("e2", "slack:t")]))
        .then_error(PullWatcherDecideError::NoChanges);
}

#[test]
fn pull_and_ack_inbox_lease_the_oldest_event_per_thread() {
    let (state, _) = run(PullWatcherState::default(), &register(0, sync()));
    let (state, _) = run(
        state,
        &command(PullWatcherAction::PushInbox {
            key: "slack".to_owned(),
            events: vec![inbox("e1", "slack:t"), inbox("e2", "slack:t"), inbox("e3", "slack:u")],
        }),
    );
    let heads: Vec<_> = state
        .inbox_heads("slack", 0)
        .iter()
        .map(|item| item.event.id.clone())
        .collect();
    assert_eq!(heads, ["e1", "e3"]);
    let (state, _) = run(
        state,
        &command(PullWatcherAction::PullInbox {
            key: "slack".to_owned(),
            limit: 5,
            now: 0,
            visible: heads,
            tokens: tokens(&["k1", "k2"]),
        }),
    );
    assert_eq!(
        state.inbox_pending("slack", "e1").unwrap().lease.as_ref().unwrap().key,
        "k1"
    );
    assert_eq!(
        state.inbox_pending("slack", "e3").unwrap().lease.as_ref().unwrap().key,
        "k2"
    );

    TestCase::<PullWatcherCommand>::new()
        .given_state(state.clone())
        .when(command(PullWatcherAction::AckInbox {
            key: "slack".to_owned(),
            id: "e1".to_owned(),
            lease: "k2".to_owned(),
            retry: false,
            now: 1,
        }))
        .then_error(PullWatcherDecideError::StaleLease);
    let (state, _) = run(
        state,
        &command(PullWatcherAction::AckInbox {
            key: "slack".to_owned(),
            id: "e1".to_owned(),
            lease: "k1".to_owned(),
            retry: false,
            now: 1,
        }),
    );
    assert!(state.inbox_pending("slack", "e1").is_none());
    assert_eq!(state.inbox_heads("slack", 1).len(), 1);
}

#[test]
fn stored_events_round_trip_through_protobuf() {
    let (state, registered) = run(PullWatcherState::default(), &register(0, sync()));
    let (state, received) = run(
        state,
        &command(PullWatcherAction::PushInbox {
            key: "slack".to_owned(),
            events: vec![inbox("e1", "slack:t")],
        }),
    );
    let mut replayed = PullWatcherState::default();
    for event in [registered, received] {
        let encoded = event.encode().unwrap();
        let decoded = PullWatcherEvent::decode(trogon_decider::EventData::new(event.event_type().unwrap(), &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event);
        replayed = replayed.evolve(&decoded).unwrap();
    }
    assert_eq!(replayed, state);
}

#[test]
fn legacy_json_entries_replay_without_changing_serialized_fields() {
    let records = [
        r#"{"Registered":{"owner":{"person":"ada"},"activation":4,"watch":{"review":"tail"},"sync":[{"key":"slack","platform":"slack"}],"sync_activation":4,"hash":"h"}}"#,
        r#"{"Scanned":{"through":12,"matches":[{"id":"legacy","source":{"position":11,"watcher":"review","thread":"thread"},"attempts":0,"lease":null,"retry_at_ms":null}]}}"#,
        r#"{"Changed":[{"Set":{"id":"legacy","source":{"position":11,"watcher":"review","thread":"thread"},"attempts":1,"lease":{"key":"legacy-lease","until_ms":300000},"retry_at_ms":null}}]}"#,
        r#"{"WakeReserved":{"next_ms":5000}}"#,
        r#"{"InboxReceived":[{"id":"e1","key":"slack","channel":"slack:c","thread":"slack:t","event":{"channel":"slack:c"},"raw_json":null,"received_at_ms":3}]}"#,
        r#"{"InboxChanged":[{"Set":{"event":{"id":"e1","key":"slack","channel":"slack:c","thread":"slack:t","event":{"channel":"slack:c"},"raw_json":null,"received_at_ms":3},"position":0,"attempts":1,"lease":{"key":"inbox-lease","until_ms":9},"retry_at_ms":null}}]}"#,
    ];
    let mut state = PullWatcherState::default();
    for record in records {
        let entry = LegacyEntry::decode(record.as_bytes()).unwrap();
        assert_eq!(serde_json::to_string(&entry).unwrap(), record);
        state = state.evolve(&entry.into_event()).unwrap();
    }
    assert_eq!(state.after(), 12);
    assert_eq!(state.wake_after_ms(), 5000);
    assert_eq!(state.registration().unwrap().hash, "h");
    let item = state.pending("legacy").unwrap();
    assert_eq!(item.source.position, 11);
    assert_eq!(item.attempts, 1);
    assert_eq!(item.lease.as_ref().unwrap().key, "legacy-lease");
    assert_eq!(state.inbox_pending("slack", "e1").unwrap().attempts, 1);
    let removed = LegacyEntry::decode(br#"{"Changed":[{"Remove":"legacy"}]}"#).unwrap();
    state = state.evolve(&removed.into_event()).unwrap();
    assert!(state.pending("legacy").is_none());
}
