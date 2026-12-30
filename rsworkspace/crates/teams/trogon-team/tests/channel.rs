#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use trogon_decider::{Decider, EventData, EventDecode, EventType, Evolve, TestCase, WritePrecondition};
use trogon_team::{
    AdvanceReaderCursor, ArchiveChannel, CHANNEL_HISTORY_LIMIT, CHANNEL_POST_CAPACITY_LOW_MAX, ChannelError,
    ChannelEvent, ChannelPostCapacity, ChannelPrincipal, ChannelRotated, ChannelScope, ChannelState,
    ChannelStateSnapshot, ChannelStreamId, CreateChannel, DedupRecord, IdempotencyKey, JoinChannel, LeaveChannel,
    MessageId, MessagePosted, PostToChannel, PostedMeta, RotateChannel, SealedPayloadRef, filter_visible_events,
};

fn scope() -> ChannelScope {
    ChannelScope::new("tenant-a", "project-a", "checkout", "reviews").unwrap()
}

fn stream() -> ChannelStreamId {
    ChannelStreamId::try_from(scope()).unwrap()
}

fn principal(value: &str) -> ChannelPrincipal {
    ChannelPrincipal::new(value).unwrap()
}

fn payload(tag: u8) -> SealedPayloadRef {
    SealedPayloadRef::new(format!("claims/{tag}"), [tag; 32]).unwrap()
}

fn created() -> ChannelEvent {
    ChannelEvent::Created(trogon_team::ChannelCreated {
        scope: scope(),
        revision: 1,
    })
}

fn joined(name: &str, revision: u64) -> ChannelEvent {
    ChannelEvent::Joined(trogon_team::MemberJoined {
        scope: scope(),
        revision,
        principal: principal(name),
    })
}

fn left(name: &str, revision: u64) -> ChannelEvent {
    ChannelEvent::Left(trogon_team::MemberLeft {
        scope: scope(),
        revision,
        principal: principal(name),
    })
}

fn posted(name: &str, message: &str, revision: u64) -> ChannelEvent {
    ChannelEvent::Posted(MessagePosted {
        scope: scope(),
        revision,
        message_id: MessageId::new(message).unwrap(),
        sender: principal(name),
        payload: payload(revision as u8),
        reply_to: None,
        mentions: vec![],
        dedup_key: IdempotencyKey::new(format!("dedup-{message}")).unwrap(),
    })
}

#[test]
fn create_join_post_and_cursor_round_trip() {
    assert_eq!(CreateChannel::WRITE_PRECONDITION, WritePrecondition::NoStream);
    assert_eq!(JoinChannel::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    TestCase::<CreateChannel>::new()
        .given_no_history()
        .when(CreateChannel::new(stream()))
        .then([created()]);
    let history = [created()];
    TestCase::<JoinChannel>::new()
        .given(history.clone())
        .when(JoinChannel::new(stream(), NonZeroU64::MIN, principal("ada")))
        .then([joined("ada", 2)]);
    let history = [created(), joined("ada", 2)];
    let post = PostToChannel::new(
        stream(),
        NonZeroU64::new(2).unwrap(),
        principal("ada"),
        MessageId::new("m1").unwrap(),
        IdempotencyKey::new("dedup-m1").unwrap(),
        payload(3),
        None,
        vec![],
    );
    let expected = MessagePosted {
        scope: scope(),
        revision: 3,
        message_id: MessageId::new("m1").unwrap(),
        sender: principal("ada"),
        payload: payload(3),
        reply_to: None,
        mentions: vec![],
        dedup_key: IdempotencyKey::new("dedup-m1").unwrap(),
    };
    TestCase::<PostToChannel>::new()
        .given(history.clone())
        .when(post)
        .then([ChannelEvent::Posted(expected)]);
    let history = [created(), joined("ada", 2), posted("ada", "m1", 3)];
    TestCase::<AdvanceReaderCursor>::new()
        .given(history)
        .when(AdvanceReaderCursor::new(
            stream(),
            NonZeroU64::new(3).unwrap(),
            principal("ada"),
            3,
        ))
        .then([ChannelEvent::CursorAdvanced(trogon_team::ReaderCursorAdvanced {
            scope: scope(),
            revision: 4,
            principal: principal("ada"),
            cursor: 3,
        })]);
}

#[test]
fn visibility_hides_pre_join_gap_and_post_leave_history() {
    let events = [
        created(),
        joined("ada", 2),
        posted("ada", "early", 3),
        left("ada", 4),
        joined("sol", 5),
        posted("sol", "mid", 6),
        joined("ada", 7),
        posted("sol", "late", 8),
    ];
    let state = ChannelState::replay(&stream(), &events).unwrap();
    let visible = filter_visible_events(&state, &principal("ada"), &events, None, 16).unwrap();
    assert_eq!(
        visible.iter().map(|post| post.message_id.as_str()).collect::<Vec<_>>(),
        ["late"]
    );
    assert!(filter_visible_events(&state, &principal("kit"), &events, None, 16).is_err());
}

#[test]
fn after_cursor_pages_without_replaying_acked_or_pre_rejoin_posts() {
    let events = [
        created(),
        joined("ada", 2),
        joined("sol", 3),
        posted("ada", "a", 4),
        posted("ada", "b", 5),
        posted("ada", "c", 6),
        ChannelEvent::CursorAdvanced(trogon_team::ReaderCursorAdvanced {
            scope: scope(),
            revision: 7,
            principal: principal("ada"),
            cursor: 4,
        }),
        left("ada", 8),
        posted("sol", "hidden", 9),
        joined("ada", 10),
        posted("sol", "d", 11),
        posted("sol", "e", 12),
    ];
    let state = ChannelState::replay(&stream(), &events).unwrap();
    let first = filter_visible_events(&state, &principal("ada"), &events, None, 1).unwrap();
    assert_eq!(
        first.iter().map(|post| post.message_id.as_str()).collect::<Vec<_>>(),
        ["d"]
    );
    let next = filter_visible_events(&state, &principal("ada"), &events, Some(11), 1).unwrap();
    assert_eq!(
        next.iter().map(|post| post.message_id.as_str()).collect::<Vec<_>>(),
        ["e"]
    );
    let clamped = filter_visible_events(&state, &principal("ada"), &events, Some(2), 8).unwrap();
    assert_eq!(
        clamped.iter().map(|post| post.message_id.as_str()).collect::<Vec<_>>(),
        ["d", "e"]
    );
    assert!(
        filter_visible_events(&state, &principal("ada"), &events, Some(12), 8)
            .unwrap()
            .is_empty()
    );
    assert_eq!(state.cursor(&principal("ada")), Some(10));
}

#[test]
fn dedup_reply_archive_and_stale_writes_fail_closed() {
    let base = [created(), joined("ada", 2), posted("ada", "m1", 3)];
    TestCase::<PostToChannel>::new()
        .given(base.clone())
        .when(PostToChannel::new(
            stream(),
            NonZeroU64::new(3).unwrap(),
            principal("ada"),
            MessageId::new("m1").unwrap(),
            IdempotencyKey::new("dedup-m1").unwrap(),
            payload(3),
            None,
            vec![],
        ))
        .then_error(ChannelError::AlreadyAccepted);
    TestCase::<PostToChannel>::new()
        .given(base.clone())
        .when(PostToChannel::new(
            stream(),
            NonZeroU64::new(3).unwrap(),
            principal("ada"),
            MessageId::new("m2").unwrap(),
            IdempotencyKey::new("dedup-m1").unwrap(),
            payload(9),
            None,
            vec![],
        ))
        .then_error(ChannelError::IdempotencyConflict);
    TestCase::<PostToChannel>::new()
        .given(base.clone())
        .when(PostToChannel::new(
            stream(),
            NonZeroU64::new(3).unwrap(),
            principal("ada"),
            MessageId::new("m2").unwrap(),
            IdempotencyKey::new("k2").unwrap(),
            payload(4),
            Some(MessageId::new("missing").unwrap()),
            vec![],
        ))
        .then_error(ChannelError::InvalidReply);
    let archived = [
        created(),
        joined("ada", 2),
        ChannelEvent::Archived(trogon_team::ChannelArchived {
            scope: scope(),
            revision: 3,
        }),
    ];
    TestCase::<PostToChannel>::new()
        .given(archived)
        .when(PostToChannel::new(
            stream(),
            NonZeroU64::new(3).unwrap(),
            principal("ada"),
            MessageId::new("m9").unwrap(),
            IdempotencyKey::new("k9").unwrap(),
            payload(4),
            None,
            vec![],
        ))
        .then_error(ChannelError::Archived);
    TestCase::<ArchiveChannel>::new()
        .given([created()])
        .when(ArchiveChannel::new(stream(), NonZeroU64::new(2).unwrap()))
        .then_error(ChannelError::StaleRevision);
    TestCase::<LeaveChannel>::new()
        .given([created(), joined("ada", 2)])
        .when(LeaveChannel::new(stream(), NonZeroU64::MIN, principal("ada")))
        .then_error(ChannelError::StaleRevision);
}

#[test]
fn opaque_channel_scopes_stay_independent() {
    let other = ChannelScope::new("tenant-a", "project-a", "checkout", "ops").unwrap();
    let other_stream = ChannelStreamId::try_from(other.clone()).unwrap();
    TestCase::<CreateChannel>::new()
        .given_no_history()
        .when(CreateChannel::new(other_stream.clone()))
        .then([ChannelEvent::Created(trogon_team::ChannelCreated {
            scope: other,
            revision: 1,
        })]);
    assert_ne!(stream().as_ref(), other_stream.as_ref());
}

#[test]
fn retry_matches_original_sender_and_mentions_require_current_membership() {
    let base = [created(), joined("ada", 2), joined("sol", 3), posted("ada", "m1", 4)];
    let post = |sender: &str, id: &str, rev: u64, mentions| {
        PostToChannel::new(
            stream(),
            NonZeroU64::new(rev).unwrap(),
            principal(sender),
            MessageId::new(id).unwrap(),
            IdempotencyKey::new("dedup-m1").unwrap(),
            payload(4),
            None,
            mentions,
        )
    };
    let state = ChannelState::replay(&stream(), &base).unwrap();
    TestCase::<PostToChannel>::new()
        .given(base.clone())
        .when(post("ada", "m1", 3, vec![]))
        .then_error(ChannelError::AlreadyAccepted);
    TestCase::<PostToChannel>::new()
        .given(base.clone())
        .when(post("sol", "m2", 4, vec![principal("ada")]))
        .then([ChannelEvent::Posted(MessagePosted {
            scope: scope(),
            revision: 5,
            message_id: MessageId::new("m2").unwrap(),
            sender: principal("sol"),
            payload: payload(4),
            reply_to: None,
            mentions: vec![principal("ada")],
            dedup_key: IdempotencyKey::new("dedup-m1").unwrap(),
        })]);
    for mentions in [vec![principal("unknown")], vec![principal("ada"), principal("ada")]] {
        TestCase::<PostToChannel>::new()
            .given(base.clone())
            .when(post("sol", "m2", 4, mentions))
            .then_error(ChannelError::InvalidMention);
    }
    assert!(
        filter_visible_events(&state, &principal("sol"), &base, None, 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn channel_history_limit_is_4096_events() {
    assert_eq!(CHANNEL_HISTORY_LIMIT.get(), 4096);
}

#[test]
fn bounded_history_never_commits_an_unreadable_revision() {
    let max = trogon_team::CHANNEL_HISTORY_LIMIT;
    let mut history = vec![created()];
    for revision in 2..=max.get() {
        history.push(joined(&format!("reader-{revision}"), revision));
    }
    TestCase::<ArchiveChannel>::new()
        .given(history.iter().cloned())
        .when(ArchiveChannel::new(stream(), max))
        .then_error(ChannelError::HistoryLimit);
    history.push(joined("overflow", max.get() + 1));
    assert_eq!(
        ChannelState::replay(&stream(), &history),
        Err(ChannelError::HistoryLimit)
    );
    for id in [" ", " reviews", "reviews\n", &"x".repeat(129)] {
        assert_eq!(
            ChannelScope::new("tenant", "project", "team", id),
            Err(ChannelError::InvalidScope)
        );
    }
}

/// Admission depends on join positions, cursors and the latest post. Omit earlier
/// posts here and exercise full replay separately at the hard limit.
fn state_until(revision: u64, readers: &[&str]) -> ChannelState {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    assert!((1..=limit).contains(&revision));
    assert!(!readers.is_empty());
    let mut members = BTreeMap::new();
    let mut cursors = BTreeMap::new();
    for (offset, name) in readers.iter().enumerate() {
        let joined_at = 2 + offset as u64;
        if joined_at > revision {
            break;
        }
        members.insert(principal(name), joined_at);
        cursors.insert(principal(name), joined_at);
    }
    let mut posts = BTreeMap::new();
    let join_end = (1 + members.len() as u64).min(revision);
    if revision > join_end {
        let author = readers[0];
        posts.insert(
            MessageId::new(format!("m{revision}")).unwrap(),
            PostedMeta {
                revision,
                sender: principal(author),
                payload: payload(revision as u8),
            },
        );
    }
    ChannelState::from(ChannelStateSnapshot {
        scope: Some(scope()),
        revision: Some(revision),
        archived: false,
        successor_channel_id: None,
        members,
        cursors,
        posts,
        dedup: BTreeMap::new(),
    })
}

fn leave_cmd(expected: u64, name: &str) -> LeaveChannel {
    LeaveChannel::new(stream(), NonZeroU64::new(expected).unwrap(), principal(name))
}

fn cursor_cmd(expected: u64, name: &str, cursor: u64) -> AdvanceReaderCursor {
    AdvanceReaderCursor::new(stream(), NonZeroU64::new(expected).unwrap(), principal(name), cursor)
}

fn post_cmd(expected: u64, message: &str) -> PostToChannel {
    PostToChannel::new(
        stream(),
        NonZeroU64::new(expected).unwrap(),
        principal("ada"),
        MessageId::new(message).unwrap(),
        IdempotencyKey::new(format!("dedup-{message}")).unwrap(),
        payload((expected as u8).wrapping_add(1)),
        None,
        vec![],
    )
}

fn join_cmd(expected: u64, name: &str) -> JoinChannel {
    JoinChannel::new(stream(), NonZeroU64::new(expected).unwrap(), principal(name))
}

fn archive_cmd(expected: u64) -> ArchiveChannel {
    ArchiveChannel::new(stream(), NonZeroU64::new(expected).unwrap())
}

fn successor_scope(channel_id: &str) -> ChannelScope {
    ChannelScope::new("tenant-a", "project-a", "checkout", channel_id).unwrap()
}

fn successor_stream(channel_id: &str) -> ChannelStreamId {
    ChannelStreamId::try_from(successor_scope(channel_id)).unwrap()
}

fn rotate_cmd(expected: u64, successor: &str) -> RotateChannel {
    RotateChannel::new(
        stream(),
        NonZeroU64::new(expected).unwrap(),
        successor_stream(successor),
    )
}

fn rotated(revision: u64, successor: &str) -> ChannelEvent {
    ChannelEvent::Rotated(ChannelRotated {
        scope: scope(),
        revision,
        successor_channel_id: successor.into(),
    })
}

fn cursor_advanced(name: &str, revision: u64, cursor: u64) -> ChannelEvent {
    ChannelEvent::CursorAdvanced(trogon_team::ReaderCursorAdvanced {
        scope: scope(),
        revision,
        principal: principal(name),
        cursor,
    })
}

fn archived(revision: u64) -> ChannelEvent {
    ChannelEvent::Archived(trogon_team::ChannelArchived {
        scope: scope(),
        revision,
    })
}

fn assert_ordinary_writes_hit_history_limit(state: &ChannelState, expected: u64) {
    TestCase::<PostToChannel>::new()
        .given_state(state.clone())
        .when(post_cmd(expected, "crowding"))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<JoinChannel>::new()
        .given_state(state.clone())
        .when(join_cmd(expected, "new-reader"))
        .then_error(ChannelError::HistoryLimit);
}

/// Two unread members need 2 leaves + 2 catch-ups + 1 open-archive slot.
const TWO_READER_EXIT_RESERVE: u64 = 5;

#[test]
fn history_limit_keeps_exits_cursors_and_archive_for_each_active_reader() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let before_last = state_until(last_post_rev - 1, &["ada", "sol"]);
    let near_ceiling = posted("ada", "near-ceiling", last_post_rev);
    TestCase::<PostToChannel>::new()
        .given_state(before_last.clone())
        .when(post_cmd(last_post_rev - 1, "near-ceiling"))
        .then([near_ceiling.clone()]);
    let at_reserve = before_last.evolve(&near_ceiling).unwrap();
    assert_ordinary_writes_hit_history_limit(&at_reserve, last_post_rev);

    // Archive may consume the open-channel archive slot once posts are blocked, as long as
    // every member can still catch up and leave afterward.
    TestCase::<ArchiveChannel>::new()
        .given_state(at_reserve.clone())
        .when(archive_cmd(last_post_rev))
        .then([archived(last_post_rev + 1)]);
    let after_archive = at_reserve.clone().evolve(&archived(last_post_rev + 1)).unwrap();
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_archive.clone())
        .when(cursor_cmd(last_post_rev + 1, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 2, last_post_rev)]);
    let after_archive_ada = after_archive
        .evolve(&cursor_advanced("ada", last_post_rev + 2, last_post_rev))
        .unwrap();
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_archive_ada.clone())
        .when(cursor_cmd(last_post_rev + 2, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 3, last_post_rev)]);
    let after_archive_both = after_archive_ada
        .evolve(&cursor_advanced("sol", last_post_rev + 3, last_post_rev))
        .unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_archive_both.clone())
        .when(leave_cmd(last_post_rev + 3, "ada"))
        .then([left("ada", last_post_rev + 4)]);
    let after_archive_ada_left = after_archive_both.evolve(&left("ada", last_post_rev + 4)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_archive_ada_left)
        .when(leave_cmd(last_post_rev + 4, "sol"))
        .then([left("sol", last_post_rev + 5)]);

    // Catch-up first, then leave, then archive also fits the same ceiling.
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(at_reserve.clone())
        .when(cursor_cmd(last_post_rev, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 1, last_post_rev)]);
    let after_ada = at_reserve
        .clone()
        .evolve(&cursor_advanced("ada", last_post_rev + 1, last_post_rev))
        .unwrap();
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_ada.clone())
        .when(cursor_cmd(last_post_rev + 1, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 2, last_post_rev)]);
    let after_both = after_ada
        .evolve(&cursor_advanced("sol", last_post_rev + 2, last_post_rev))
        .unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_both.clone())
        .when(leave_cmd(last_post_rev + 2, "ada"))
        .then([left("ada", last_post_rev + 3)]);
    let after_ada_left = after_both.evolve(&left("ada", last_post_rev + 3)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_ada_left.clone())
        .when(leave_cmd(last_post_rev + 3, "sol"))
        .then([left("sol", last_post_rev + 4)]);
    let emptied = after_ada_left.evolve(&left("sol", last_post_rev + 4)).unwrap();
    TestCase::<ArchiveChannel>::new()
        .given_state(emptied.clone())
        .when(archive_cmd(last_post_rev + 4))
        .then([archived(last_post_rev + 5)]);
    let closed = emptied.evolve(&archived(last_post_rev + 5)).unwrap();
    assert!(!closed.is_member(&principal("ada")));
    assert!(!closed.is_member(&principal("sol")));
    assert!(closed.snapshot().archived);
    assert_eq!(closed.snapshot().revision, Some(limit));
}

#[test]
fn history_limit_rejects_partial_advances_that_would_trap_other_readers() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = state_until(last_post_rev, &["ada", "sol"]);
    let mid = last_post_rev - 1;
    assert!(mid > 3, "need room for a partial cursor below the tip");

    TestCase::<AdvanceReaderCursor>::new()
        .given_state(at_reserve.clone())
        .when(cursor_cmd(last_post_rev, "ada", mid))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(at_reserve.clone())
        .when(cursor_cmd(last_post_rev, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 1, last_post_rev)]);
    let after_ada = at_reserve
        .evolve(&cursor_advanced("ada", last_post_rev + 1, last_post_rev))
        .unwrap();
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_ada.clone())
        .when(cursor_cmd(last_post_rev + 1, "ada", last_post_rev + 1))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<LeaveChannel>::new()
        .given_state(after_ada)
        .when(leave_cmd(last_post_rev + 1, "sol"))
        .then([left("sol", last_post_rev + 2)]);
}

#[test]
fn history_limit_allows_leave_inside_reserve_from_folded_snapshot() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    // Legacy/full histories may already sit inside what a live reserve would protect.
    let inside_reserve = state_until(limit - 2, &["ada", "sol"]);
    assert!(inside_reserve.is_member(&principal("ada")));
    assert_ordinary_writes_hit_history_limit(&inside_reserve, limit - 2);
    TestCase::<ArchiveChannel>::new()
        .given_state(inside_reserve.clone())
        .when(archive_cmd(limit - 2))
        .then_error(ChannelError::HistoryLimit);

    TestCase::<LeaveChannel>::new()
        .given_state(inside_reserve.clone())
        .when(leave_cmd(limit - 2, "ada"))
        .then([left("ada", limit - 1)]);
    let after_ada = inside_reserve.clone().evolve(&left("ada", limit - 1)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_ada.clone())
        .when(leave_cmd(limit - 1, "sol"))
        .then([left("sol", limit)]);
    let emptied = after_ada.evolve(&left("sol", limit)).unwrap();
    assert!(!emptied.is_member(&principal("ada")));
    assert!(!emptied.is_member(&principal("sol")));
    assert_eq!(emptied.snapshot().revision, Some(limit));
    assert_eq!(
        inside_reserve.evolve(&posted("ada", "overflow", limit + 1)),
        Err(ChannelError::HistoryLimit)
    );
}

#[test]
fn history_limit_reserves_archive_while_open_then_allows_member_exit() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    // One caught-up member still needs leave + archive while open.
    let history = state_until(limit - 3, &["ada"])
        .evolve(&cursor_advanced("ada", limit - 2, limit - 3))
        .unwrap();
    TestCase::<PostToChannel>::new()
        .given_state(history.clone())
        .when(post_cmd(limit - 2, "crowding"))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<ArchiveChannel>::new()
        .given_state(history.clone())
        .when(archive_cmd(limit - 2))
        .then([archived(limit - 1)]);
    TestCase::<LeaveChannel>::new()
        .given_state(history.evolve(&archived(limit - 1)).unwrap())
        .when(leave_cmd(limit - 1, "ada"))
        .then([left("ada", limit)]);
}

#[test]
fn post_admit_shares_capacity_decision_without_sealed_payload() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = state_until(last_post_rev, &["ada", "sol"]);
    let expected = NonZeroU64::new(last_post_rev).unwrap();
    assert_eq!(
        PostToChannel::admit(&at_reserve, &stream(), expected),
        Err(ChannelError::HistoryLimit)
    );
    TestCase::<PostToChannel>::new()
        .given_state(at_reserve)
        .when(post_cmd(last_post_rev, "crowding"))
        .then_error(ChannelError::HistoryLimit);
}

#[test]
fn rejoin_at_exit_reserve_cannot_trap_remaining_reader() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = state_until(last_post_rev, &["ada", "sol"]);
    TestCase::<LeaveChannel>::new()
        .given_state(at_reserve.clone())
        .when(leave_cmd(last_post_rev, "ada"))
        .then([left("ada", last_post_rev + 1)]);
    let after_leave = at_reserve.evolve(&left("ada", last_post_rev + 1)).unwrap();

    // A rejoin (or any new join) would consume the slot sol still needs to catch up,
    // leave, and keep the open-channel archive reserve.
    TestCase::<JoinChannel>::new()
        .given_state(after_leave.clone())
        .when(join_cmd(last_post_rev + 1, "ada"))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<JoinChannel>::new()
        .given_state(after_leave.clone())
        .when(join_cmd(last_post_rev + 1, "kit"))
        .then_error(ChannelError::HistoryLimit);

    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_leave.clone())
        .when(cursor_cmd(last_post_rev + 1, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 2, last_post_rev)]);
    let after_sol = after_leave
        .evolve(&cursor_advanced("sol", last_post_rev + 2, last_post_rev))
        .unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_sol.clone())
        .when(leave_cmd(last_post_rev + 2, "sol"))
        .then([left("sol", last_post_rev + 3)]);
    TestCase::<ArchiveChannel>::new()
        .given_state(after_sol.evolve(&left("sol", last_post_rev + 3)).unwrap())
        .when(archive_cmd(last_post_rev + 3))
        .then([archived(last_post_rev + 4)]);
}

fn assert_post_admit_parity(state: &ChannelState, expected_revision: u64, capacity: ChannelPostCapacity) {
    assert_eq!(state.post_capacity(), Some(capacity));
    let expected = NonZeroU64::new(expected_revision).unwrap();
    match capacity {
        ChannelPostCapacity::Exhausted => {
            assert_eq!(
                PostToChannel::admit(state, &stream(), expected),
                Err(ChannelError::HistoryLimit)
            );
        }
        ChannelPostCapacity::Available | ChannelPostCapacity::Low => {
            assert!(PostToChannel::admit(state, &stream(), expected).is_ok());
        }
    }
}

#[test]
fn post_capacity_none_until_created_open_and_bands_match_admission() {
    assert_eq!(ChannelState::default().post_capacity(), None);
    assert_eq!(
        ChannelState::replay(&stream(), &[created()]).unwrap().post_capacity(),
        Some(ChannelPostCapacity::Available)
    );

    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;

    // limit - revision alone would look like five free slots here; the two-reader exit
    // reserve exhausts posts instead.
    let exhausted = state_until(last_post_rev, &["ada", "sol"]);
    assert_eq!(limit - exhausted.snapshot().revision.unwrap(), TWO_READER_EXIT_RESERVE);
    assert_post_admit_parity(&exhausted, last_post_rev, ChannelPostCapacity::Exhausted);

    assert_post_admit_parity(
        &state_until(last_post_rev - 1, &["ada", "sol"]),
        last_post_rev - 1,
        ChannelPostCapacity::Low,
    );
    assert_post_admit_parity(
        &state_until(last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX, &["ada", "sol"]),
        last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX,
        ChannelPostCapacity::Low,
    );
    assert_post_admit_parity(
        &state_until(last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX - 1, &["ada", "sol"]),
        last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX - 1,
        ChannelPostCapacity::Available,
    );
}

#[test]
fn post_capacity_tracks_leave_cursor_and_archive_near_limit() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = state_until(last_post_rev, &["ada", "sol"]);
    assert_post_admit_parity(&at_reserve, last_post_rev, ChannelPostCapacity::Exhausted);

    // Catch-up alone does not free post slots: a new tip recreates the same catch-ups.
    let after_ada = at_reserve
        .clone()
        .evolve(&cursor_advanced("ada", last_post_rev + 1, last_post_rev))
        .unwrap();
    let after_both = after_ada
        .evolve(&cursor_advanced("sol", last_post_rev + 2, last_post_rev))
        .unwrap();
    assert_post_admit_parity(&after_both, last_post_rev + 2, ChannelPostCapacity::Exhausted);

    // One leave shrinks the exit reserve so a single post fits (Low), then Exhausted again.
    let after_leave = at_reserve.clone().evolve(&left("sol", last_post_rev + 1)).unwrap();
    assert_post_admit_parity(&after_leave, last_post_rev + 1, ChannelPostCapacity::Low);
    let final_post = posted("ada", "freed", last_post_rev + 2);
    TestCase::<PostToChannel>::new()
        .given_state(after_leave.clone())
        .when(post_cmd(last_post_rev + 1, "freed"))
        .then([final_post.clone()]);
    let after_post = after_leave.evolve(&final_post).unwrap();
    assert_post_admit_parity(&after_post, last_post_rev + 2, ChannelPostCapacity::Exhausted);

    // Open-channel archive reports no post capacity; member exit still fits afterward.
    TestCase::<ArchiveChannel>::new()
        .given_state(at_reserve.clone())
        .when(archive_cmd(last_post_rev))
        .then([archived(last_post_rev + 1)]);
    let archived_open = at_reserve.evolve(&archived(last_post_rev + 1)).unwrap();
    assert!(archived_open.snapshot().archived);
    assert_eq!(archived_open.post_capacity(), None);
    TestCase::<LeaveChannel>::new()
        .given_state(archived_open)
        .when(leave_cmd(last_post_rev + 1, "ada"))
        .then([left("ada", last_post_rev + 2)]);
}

#[test]
fn rejoin_with_capacity_starts_a_new_visibility_generation() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    // Headroom for leave → absent post → rejoin, while sol keeps catch-up, leave,
    // and the open-channel archive reserve.
    let tip = limit - 7;
    let base = state_until(tip, &["ada", "sol"]);
    TestCase::<LeaveChannel>::new()
        .given_state(base.clone())
        .when(leave_cmd(tip, "ada"))
        .then([left("ada", tip + 1)]);
    let after_leave = base.evolve(&left("ada", tip + 1)).unwrap();
    let while_away = ChannelEvent::Posted(MessagePosted {
        scope: scope(),
        revision: tip + 2,
        message_id: MessageId::new("while-away").unwrap(),
        sender: principal("sol"),
        payload: payload((tip as u8).wrapping_add(2)),
        reply_to: None,
        mentions: vec![],
        dedup_key: IdempotencyKey::new("dedup-while-away").unwrap(),
    });
    TestCase::<PostToChannel>::new()
        .given_state(after_leave.clone())
        .when(PostToChannel::new(
            stream(),
            NonZeroU64::new(tip + 1).unwrap(),
            principal("sol"),
            MessageId::new("while-away").unwrap(),
            IdempotencyKey::new("dedup-while-away").unwrap(),
            payload((tip as u8).wrapping_add(2)),
            None,
            vec![],
        ))
        .then([while_away.clone()]);
    let after_absent_post = after_leave.evolve(&while_away).unwrap();

    TestCase::<JoinChannel>::new()
        .given_state(after_absent_post.clone())
        .when(join_cmd(tip + 2, "ada"))
        .then([joined("ada", tip + 3)]);
    let after_rejoin = after_absent_post.evolve(&joined("ada", tip + 3)).unwrap();

    assert_eq!(after_rejoin.join_revision(&principal("ada")), Some(tip + 3));
    assert_eq!(after_rejoin.cursor(&principal("ada")), Some(tip + 3));
    assert!(
        after_rejoin
            .posted(&MessageId::new(format!("m{tip}")).unwrap())
            .is_some()
    );
    assert!(after_rejoin.posted(&MessageId::new("while-away").unwrap()).is_some());
    assert!(!after_rejoin.is_visible_to(&principal("ada"), tip));
    assert!(!after_rejoin.is_visible_to(&principal("ada"), tip + 2));
    // No event vector: visibility is decided from the folded snapshot membership floor.
    let visible = filter_visible_events(&after_rejoin, &principal("ada"), &[], None, 16).unwrap();
    assert!(visible.is_empty());
    let clamped = filter_visible_events(&after_rejoin, &principal("ada"), &[], Some(2), 16).unwrap();
    assert!(clamped.is_empty());

    // Sol still has catch-up and leave room after the rejoin consumed a slot.
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_rejoin.clone())
        .when(cursor_cmd(tip + 3, "sol", tip + 2))
        .then([cursor_advanced("sol", tip + 4, tip + 2)]);
    let after_sol = after_rejoin.evolve(&cursor_advanced("sol", tip + 4, tip + 2)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_sol.clone())
        .when(leave_cmd(tip + 4, "sol"))
        .then([left("sol", tip + 5)]);
    let after_sol_left = after_sol.evolve(&left("sol", tip + 5)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_sol_left.clone())
        .when(leave_cmd(tip + 5, "ada"))
        .then([left("ada", tip + 6)]);
    TestCase::<ArchiveChannel>::new()
        .given_state(after_sol_left.evolve(&left("ada", tip + 6)).unwrap())
        .when(archive_cmd(tip + 6))
        .then([archived(tip + 7)]);
}

/// Three unread members need 3 leaves + 3 catch-ups + 1 open-archive slot.
const THREE_READER_EXIT_RESERVE: u64 = 7;

#[test]
fn history_limit_scales_exit_reserve_for_three_active_readers() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - THREE_READER_EXIT_RESERVE;
    let at_reserve = state_until(last_post_rev, &["ada", "sol", "kit"]);
    assert_ordinary_writes_hit_history_limit(&at_reserve, last_post_rev);
    assert_post_admit_parity(&at_reserve, last_post_rev, ChannelPostCapacity::Exhausted);

    TestCase::<AdvanceReaderCursor>::new()
        .given_state(at_reserve.clone())
        .when(cursor_cmd(last_post_rev, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 1, last_post_rev)]);
    let after_ada = at_reserve
        .evolve(&cursor_advanced("ada", last_post_rev + 1, last_post_rev))
        .unwrap();
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_ada.clone())
        .when(cursor_cmd(last_post_rev + 1, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 2, last_post_rev)]);
    let after_sol = after_ada
        .evolve(&cursor_advanced("sol", last_post_rev + 2, last_post_rev))
        .unwrap();
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_sol.clone())
        .when(cursor_cmd(last_post_rev + 2, "kit", last_post_rev))
        .then([cursor_advanced("kit", last_post_rev + 3, last_post_rev)]);
    let after_all = after_sol
        .evolve(&cursor_advanced("kit", last_post_rev + 3, last_post_rev))
        .unwrap();

    TestCase::<LeaveChannel>::new()
        .given_state(after_all.clone())
        .when(leave_cmd(last_post_rev + 3, "ada"))
        .then([left("ada", last_post_rev + 4)]);
    let after_ada_left = after_all.evolve(&left("ada", last_post_rev + 4)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_ada_left.clone())
        .when(leave_cmd(last_post_rev + 4, "sol"))
        .then([left("sol", last_post_rev + 5)]);
    let after_sol_left = after_ada_left.evolve(&left("sol", last_post_rev + 5)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_sol_left.clone())
        .when(leave_cmd(last_post_rev + 5, "kit"))
        .then([left("kit", last_post_rev + 6)]);
    let emptied = after_sol_left.evolve(&left("kit", last_post_rev + 6)).unwrap();
    TestCase::<ArchiveChannel>::new()
        .given_state(emptied)
        .when(archive_cmd(last_post_rev + 6))
        .then([archived(last_post_rev + 7)]);
}

#[test]
fn keyed_post_retry_at_exhausted_capacity_stays_already_accepted() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let tip_id = MessageId::new(format!("m{last_post_rev}")).unwrap();
    let tip_key = IdempotencyKey::new(format!("dedup-m{last_post_rev}")).unwrap();
    let tip_payload = payload(last_post_rev as u8);
    let mut snapshot = state_until(last_post_rev, &["ada", "sol"]).snapshot().clone();
    // Fold the tip into dedup so an exact retry is recognized without replaying history.
    snapshot.dedup.entry(principal("ada")).or_default().insert(
        tip_key.clone(),
        DedupRecord {
            message_id: tip_id.clone(),
            payload: tip_payload.clone(),
            reply_to: None,
            mentions: vec![],
        },
    );
    let at_reserve = ChannelState::from(snapshot);
    assert_post_admit_parity(&at_reserve, last_post_rev, ChannelPostCapacity::Exhausted);

    let retry = PostToChannel::new(
        stream(),
        NonZeroU64::new(last_post_rev).unwrap(),
        principal("ada"),
        tip_id,
        tip_key,
        tip_payload,
        None,
        vec![],
    );
    TestCase::<PostToChannel>::new()
        .given_state(at_reserve.clone())
        .when(retry)
        .then_error(ChannelError::AlreadyAccepted);
    TestCase::<PostToChannel>::new()
        .given_state(at_reserve)
        .when(post_cmd(last_post_rev, "crowding"))
        .then_error(ChannelError::HistoryLimit);
}

#[test]
fn leave_unblocks_one_post_then_exhausts_again_for_remaining_reader() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = state_until(last_post_rev, &["ada", "sol"]);
    TestCase::<LeaveChannel>::new()
        .given_state(at_reserve.clone())
        .when(leave_cmd(last_post_rev, "sol"))
        .then([left("sol", last_post_rev + 1)]);
    let after_leave = at_reserve.evolve(&left("sol", last_post_rev + 1)).unwrap();
    assert_post_admit_parity(&after_leave, last_post_rev + 1, ChannelPostCapacity::Low);

    let freed = posted("ada", "unblocked", last_post_rev + 2);
    TestCase::<PostToChannel>::new()
        .given_state(after_leave.clone())
        .when(post_cmd(last_post_rev + 1, "unblocked"))
        .then([freed.clone()]);
    let after_post = after_leave.evolve(&freed).unwrap();
    assert_post_admit_parity(&after_post, last_post_rev + 2, ChannelPostCapacity::Exhausted);
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_post.clone())
        .when(cursor_cmd(last_post_rev + 2, "ada", last_post_rev + 2))
        .then([cursor_advanced("ada", last_post_rev + 3, last_post_rev + 2)]);
    let after_cursor = after_post
        .evolve(&cursor_advanced("ada", last_post_rev + 3, last_post_rev + 2))
        .unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_cursor.clone())
        .when(leave_cmd(last_post_rev + 3, "ada"))
        .then([left("ada", last_post_rev + 4)]);
    TestCase::<ArchiveChannel>::new()
        .given_state(after_cursor.evolve(&left("ada", last_post_rev + 4)).unwrap())
        .when(archive_cmd(last_post_rev + 4))
        .then([archived(last_post_rev + 5)]);
}

#[test]
fn rotate_archives_with_immutable_successor_without_copying_membership() {
    assert_eq!(RotateChannel::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    let history = [created(), joined("ada", 2), posted("ada", "m1", 3)];
    TestCase::<RotateChannel>::new()
        .given(history.clone())
        .when(rotate_cmd(3, "reviews-2"))
        .then([rotated(4, "reviews-2")]);
    let state = ChannelState::replay(
        &stream(),
        &[
            created(),
            joined("ada", 2),
            posted("ada", "m1", 3),
            rotated(4, "reviews-2"),
        ],
    )
    .unwrap();
    assert!(state.snapshot().archived);
    assert_eq!(state.successor_channel_id(), Some("reviews-2"));
    assert!(state.is_member(&principal("ada")));
    assert_eq!(state.cursor(&principal("ada")), Some(2));
    assert!(state.posted(&MessageId::new("m1").unwrap()).is_some());
    assert_eq!(
        state
            .snapshot()
            .dedup
            .get(&principal("ada"))
            .and_then(|keys| keys.get(&IdempotencyKey::new("dedup-m1").unwrap()))
            .map(|record| record.message_id.as_str()),
        Some("m1")
    );

    TestCase::<PostToChannel>::new()
        .given_state(state.clone())
        .when(post_cmd(4, "after-rotate"))
        .then_error(ChannelError::Archived);
    TestCase::<JoinChannel>::new()
        .given_state(state.clone())
        .when(join_cmd(4, "sol"))
        .then_error(ChannelError::Archived);
    TestCase::<ArchiveChannel>::new()
        .given_state(state.clone())
        .when(archive_cmd(4))
        .then_error(ChannelError::Archived);
    TestCase::<RotateChannel>::new()
        .given_state(state.clone())
        .when(rotate_cmd(4, "reviews-3"))
        .then_error(ChannelError::Archived);

    TestCase::<AdvanceReaderCursor>::new()
        .given_state(state.clone())
        .when(cursor_cmd(4, "ada", 3))
        .then([cursor_advanced("ada", 5, 3)]);
    TestCase::<LeaveChannel>::new()
        .given_state(state.evolve(&cursor_advanced("ada", 5, 3)).unwrap())
        .when(leave_cmd(5, "ada"))
        .then([left("ada", 6)]);
}

#[test]
fn rotate_rejects_invalid_same_id_and_cross_scope_successors_on_decide_and_replay() {
    let open = [created(), joined("ada", 2)];
    TestCase::<RotateChannel>::new()
        .given(open.clone())
        .when(rotate_cmd(2, "reviews"))
        .then_error(ChannelError::InvalidSuccessor);
    for (tenant, project, team, channel) in [
        ("other-tenant", "project-a", "checkout", "reviews-2"),
        ("tenant-a", "other-project", "checkout", "reviews-2"),
        ("tenant-a", "project-a", "other-team", "reviews-2"),
    ] {
        let foreign = ChannelStreamId::try_from(ChannelScope::new(tenant, project, team, channel).unwrap()).unwrap();
        TestCase::<RotateChannel>::new()
            .given(open.clone())
            .when(RotateChannel::new(stream(), NonZeroU64::new(2).unwrap(), foreign))
            .then_error(ChannelError::InvalidSuccessor);
    }

    let same = [
        created(),
        joined("ada", 2),
        ChannelEvent::Rotated(ChannelRotated {
            scope: scope(),
            revision: 3,
            successor_channel_id: "reviews".into(),
        }),
    ];
    assert_eq!(
        ChannelState::replay(&stream(), &same),
        Err(ChannelError::InvalidSuccessor)
    );
    for bad_id in ["", " reviews", "reviews\n", &"x".repeat(129)] {
        let malformed = [
            created(),
            joined("ada", 2),
            ChannelEvent::Rotated(ChannelRotated {
                scope: scope(),
                revision: 3,
                successor_channel_id: bad_id.into(),
            }),
        ];
        assert_eq!(
            ChannelState::replay(&stream(), &malformed),
            Err(ChannelError::InvalidSuccessor)
        );
    }
}

#[test]
fn rotate_rejects_stale_revision_and_second_close() {
    let open = [created(), joined("ada", 2)];
    TestCase::<RotateChannel>::new()
        .given(open.clone())
        .when(rotate_cmd(1, "reviews-2"))
        .then_error(ChannelError::StaleRevision);

    let archived_only = [created(), joined("ada", 2), archived(3)];
    TestCase::<RotateChannel>::new()
        .given(archived_only)
        .when(rotate_cmd(3, "reviews-2"))
        .then_error(ChannelError::Archived);

    let rotated_once = [created(), joined("ada", 2), rotated(3, "reviews-2")];
    TestCase::<RotateChannel>::new()
        .given(rotated_once.clone())
        .when(rotate_cmd(3, "reviews-3"))
        .then_error(ChannelError::Archived);
    TestCase::<ArchiveChannel>::new()
        .given(rotated_once.clone())
        .when(archive_cmd(3))
        .then_error(ChannelError::Archived);
    assert_eq!(
        ChannelState::replay(
            &stream(),
            &[created(), joined("ada", 2), rotated(3, "reviews-2"), archived(4)]
        ),
        Err(ChannelError::Archived)
    );
    assert_eq!(
        ChannelState::replay(
            &stream(),
            &[
                created(),
                joined("ada", 2),
                rotated(3, "reviews-2"),
                rotated(4, "reviews-3")
            ]
        ),
        Err(ChannelError::Archived)
    );
}

#[test]
fn rotate_legacy_snapshot_and_malformed_rotated_evidence_fail_closed() {
    let legacy = serde_json::json!({
        "scope": {
            "tenant_id": "tenant-a",
            "project_id": "project-a",
            "team_id": "checkout",
            "channel_id": "reviews"
        },
        "revision": 2,
        "archived": true,
        "members": {},
        "cursors": {},
        "posts": {},
        "dedup": {}
    });
    let snapshot: ChannelStateSnapshot = serde_json::from_value(legacy).unwrap();
    assert_eq!(snapshot.successor_channel_id, None);
    let legacy_state = ChannelState::from(snapshot);
    assert_eq!(legacy_state.successor_channel_id(), None);
    assert!(legacy_state.snapshot().archived);

    let rotated_state = ChannelState::replay(&stream(), &[created(), rotated(2, "reviews-2")]).unwrap();
    let encoded = serde_json::to_value(rotated_state.snapshot()).unwrap();
    assert_eq!(encoded["successor_channel_id"], "reviews-2");
    let without_successor = {
        let mut value = encoded.clone();
        value.as_object_mut().unwrap().remove("successor_channel_id");
        value
    };
    let omitted: ChannelStateSnapshot = serde_json::from_value(without_successor).unwrap();
    assert_eq!(omitted.successor_channel_id, None);

    let valid = serde_json::to_vec(&rotated(2, "reviews-2")).unwrap();
    assert_eq!(
        ChannelEvent::Rotated(ChannelRotated {
            scope: scope(),
            revision: 2,
            successor_channel_id: "reviews-2".into(),
        })
        .event_type()
        .unwrap(),
        "trogonai.teams.channel.v1.ChannelRotated"
    );
    assert!(ChannelEvent::decode(EventData::new("trogonai.teams.channel.v1.ChannelRotated", b"{not-json",)).is_err());
    assert!(ChannelEvent::decode(EventData::new("trogonai.teams.channel.v1.ChannelArchived", &valid,)).is_err());
    assert!(ChannelEvent::decode(EventData::new("trogonai.teams.channel.v1.ChannelRotated", &valid,)).is_ok());
}

#[test]
fn rotate_consumes_archive_slot_at_exhausted_capacity_and_keeps_exits() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = state_until(last_post_rev, &["ada", "sol"]);
    assert_post_admit_parity(&at_reserve, last_post_rev, ChannelPostCapacity::Exhausted);
    assert_ordinary_writes_hit_history_limit(&at_reserve, last_post_rev);

    TestCase::<RotateChannel>::new()
        .given_state(at_reserve.clone())
        .when(rotate_cmd(last_post_rev, "reviews-2"))
        .then([rotated(last_post_rev + 1, "reviews-2")]);
    let after_rotate = at_reserve
        .clone()
        .evolve(&rotated(last_post_rev + 1, "reviews-2"))
        .unwrap();
    assert!(after_rotate.snapshot().archived);
    assert_eq!(after_rotate.successor_channel_id(), Some("reviews-2"));
    assert_eq!(after_rotate.post_capacity(), None);

    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_rotate.clone())
        .when(cursor_cmd(last_post_rev + 1, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 2, last_post_rev)]);
    let after_ada = after_rotate
        .evolve(&cursor_advanced("ada", last_post_rev + 2, last_post_rev))
        .unwrap();
    TestCase::<AdvanceReaderCursor>::new()
        .given_state(after_ada.clone())
        .when(cursor_cmd(last_post_rev + 2, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 3, last_post_rev)]);
    let after_both = after_ada
        .evolve(&cursor_advanced("sol", last_post_rev + 3, last_post_rev))
        .unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_both.clone())
        .when(leave_cmd(last_post_rev + 3, "ada"))
        .then([left("ada", last_post_rev + 4)]);
    let after_ada_left = after_both.evolve(&left("ada", last_post_rev + 4)).unwrap();
    TestCase::<LeaveChannel>::new()
        .given_state(after_ada_left)
        .when(leave_cmd(last_post_rev + 4, "sol"))
        .then([left("sol", last_post_rev + 5)]);

    // Dedup evidence stays on the archived channel; rotation does not clear it.
    let tip_id = MessageId::new(format!("m{last_post_rev}")).unwrap();
    let tip_key = IdempotencyKey::new(format!("dedup-m{last_post_rev}")).unwrap();
    let tip_payload = payload(last_post_rev as u8);
    let mut snapshot = at_reserve.snapshot().clone();
    snapshot.dedup.entry(principal("ada")).or_default().insert(
        tip_key.clone(),
        DedupRecord {
            message_id: tip_id,
            payload: tip_payload,
            reply_to: None,
            mentions: vec![],
        },
    );
    let with_dedup = ChannelState::from(snapshot)
        .evolve(&rotated(last_post_rev + 1, "reviews-2"))
        .unwrap();
    assert!(
        with_dedup
            .snapshot()
            .dedup
            .get(&principal("ada"))
            .is_some_and(|keys| keys.contains_key(&tip_key))
    );
    TestCase::<PostToChannel>::new()
        .given_state(with_dedup)
        .when(post_cmd(last_post_rev + 1, "after-rotate"))
        .then_error(ChannelError::Archived);
}
