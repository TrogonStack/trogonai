#![allow(clippy::unwrap_used)]

use std::num::NonZeroU64;

use trogon_decider::{Decider, TestCase, WritePrecondition};
use trogon_team::{
    AdvanceReaderCursor, ArchiveChannel, CHANNEL_POST_CAPACITY_LOW_MAX, ChannelError, ChannelEvent,
    ChannelPostCapacity, ChannelPrincipal, ChannelScope, ChannelState, ChannelStreamId, CreateChannel, IdempotencyKey,
    JoinChannel, LeaveChannel, MessageId, MessagePosted, PostToChannel, SealedPayloadRef, filter_visible_events,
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

/// Create, join each reader in order, then fill with posts from the first reader through `revision`.
fn history_until(revision: u64, readers: &[&str]) -> Vec<ChannelEvent> {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    assert!((1..=limit).contains(&revision));
    assert!(!readers.is_empty());
    let mut history = Vec::with_capacity(revision as usize);
    history.push(created());
    if revision == 1 {
        return history;
    }
    let join_end = (1 + readers.len() as u64).min(revision);
    for (offset, name) in readers.iter().enumerate() {
        let rev = 2 + offset as u64;
        if rev > join_end {
            break;
        }
        history.push(joined(name, rev));
    }
    let author = readers[0];
    for rev in (join_end + 1)..=revision {
        history.push(posted(author, &format!("m{rev}"), rev));
    }
    history
}

fn with_event(mut history: Vec<ChannelEvent>, event: ChannelEvent) -> Vec<ChannelEvent> {
    history.push(event);
    history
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

fn assert_ordinary_writes_hit_history_limit(history: &[ChannelEvent], expected: u64) {
    TestCase::<PostToChannel>::new()
        .given(history.iter().cloned())
        .when(post_cmd(expected, "crowding"))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<JoinChannel>::new()
        .given(history.iter().cloned())
        .when(join_cmd(expected, "kit"))
        .then_error(ChannelError::HistoryLimit);
}

/// Two unread members need 2 leaves + 2 catch-ups + 1 open-archive slot.
const TWO_READER_EXIT_RESERVE: u64 = 5;

#[test]
fn history_limit_keeps_exits_cursors_and_archive_for_each_active_reader() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let before_last = history_until(last_post_rev - 1, &["ada", "sol"]);
    TestCase::<PostToChannel>::new()
        .given(before_last.iter().cloned())
        .when(post_cmd(last_post_rev - 1, "near-ceiling"))
        .then([posted("ada", "near-ceiling", last_post_rev)]);
    let at_reserve = with_event(before_last, posted("ada", "near-ceiling", last_post_rev));
    assert_ordinary_writes_hit_history_limit(&at_reserve, last_post_rev);

    // Archive may consume the open-channel archive slot once posts are blocked, as long as
    // every member can still catch up and leave afterward.
    TestCase::<ArchiveChannel>::new()
        .given(at_reserve.iter().cloned())
        .when(archive_cmd(last_post_rev))
        .then([archived(last_post_rev + 1)]);
    let after_archive = with_event(at_reserve.clone(), archived(last_post_rev + 1));
    TestCase::<AdvanceReaderCursor>::new()
        .given(after_archive.iter().cloned())
        .when(cursor_cmd(last_post_rev + 1, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 2, last_post_rev)]);
    let after_archive_ada = with_event(after_archive, cursor_advanced("ada", last_post_rev + 2, last_post_rev));
    TestCase::<AdvanceReaderCursor>::new()
        .given(after_archive_ada.iter().cloned())
        .when(cursor_cmd(last_post_rev + 2, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 3, last_post_rev)]);
    let after_archive_both = with_event(
        after_archive_ada,
        cursor_advanced("sol", last_post_rev + 3, last_post_rev),
    );
    TestCase::<LeaveChannel>::new()
        .given(after_archive_both.iter().cloned())
        .when(leave_cmd(last_post_rev + 3, "ada"))
        .then([left("ada", last_post_rev + 4)]);
    let after_archive_ada_left = with_event(after_archive_both, left("ada", last_post_rev + 4));
    TestCase::<LeaveChannel>::new()
        .given(after_archive_ada_left.iter().cloned())
        .when(leave_cmd(last_post_rev + 4, "sol"))
        .then([left("sol", last_post_rev + 5)]);

    // Catch-up first, then leave, then archive also fits the same ceiling.
    TestCase::<AdvanceReaderCursor>::new()
        .given(at_reserve.iter().cloned())
        .when(cursor_cmd(last_post_rev, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 1, last_post_rev)]);
    let after_ada = with_event(at_reserve, cursor_advanced("ada", last_post_rev + 1, last_post_rev));
    TestCase::<AdvanceReaderCursor>::new()
        .given(after_ada.iter().cloned())
        .when(cursor_cmd(last_post_rev + 1, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 2, last_post_rev)]);
    let after_both = with_event(after_ada, cursor_advanced("sol", last_post_rev + 2, last_post_rev));
    TestCase::<LeaveChannel>::new()
        .given(after_both.iter().cloned())
        .when(leave_cmd(last_post_rev + 2, "ada"))
        .then([left("ada", last_post_rev + 3)]);
    let after_ada_left = with_event(after_both, left("ada", last_post_rev + 3));
    TestCase::<LeaveChannel>::new()
        .given(after_ada_left.iter().cloned())
        .when(leave_cmd(last_post_rev + 3, "sol"))
        .then([left("sol", last_post_rev + 4)]);
    let emptied = with_event(after_ada_left, left("sol", last_post_rev + 4));
    TestCase::<ArchiveChannel>::new()
        .given(emptied.iter().cloned())
        .when(archive_cmd(last_post_rev + 4))
        .then([archived(last_post_rev + 5)]);
    let closed = with_event(emptied, archived(last_post_rev + 5));
    let exhausted = ChannelState::replay(&stream(), &closed).unwrap();
    assert!(!exhausted.is_member(&principal("ada")));
    assert!(!exhausted.is_member(&principal("sol")));
    assert!(exhausted.snapshot().archived);
    assert_eq!(exhausted.snapshot().revision, Some(limit));
}

#[test]
fn history_limit_rejects_partial_advances_that_would_trap_other_readers() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = history_until(last_post_rev, &["ada", "sol"]);
    let mid = last_post_rev - 1;
    assert!(mid > 3, "need room for a partial cursor below the tip");

    TestCase::<AdvanceReaderCursor>::new()
        .given(at_reserve.iter().cloned())
        .when(cursor_cmd(last_post_rev, "ada", mid))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<AdvanceReaderCursor>::new()
        .given(at_reserve.iter().cloned())
        .when(cursor_cmd(last_post_rev, "ada", last_post_rev))
        .then([cursor_advanced("ada", last_post_rev + 1, last_post_rev)]);
    let after_ada = with_event(at_reserve, cursor_advanced("ada", last_post_rev + 1, last_post_rev));
    TestCase::<AdvanceReaderCursor>::new()
        .given(after_ada.iter().cloned())
        .when(cursor_cmd(last_post_rev + 1, "ada", last_post_rev + 1))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<LeaveChannel>::new()
        .given(after_ada.iter().cloned())
        .when(leave_cmd(last_post_rev + 1, "sol"))
        .then([left("sol", last_post_rev + 2)]);
}

#[test]
fn history_limit_allows_leave_inside_reserve_and_replays_legacy_full_streams() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    // Legacy/full histories may already sit inside what a live reserve would protect.
    let inside_reserve = history_until(limit - 2, &["ada", "sol"]);
    assert!(
        ChannelState::replay(&stream(), &inside_reserve)
            .unwrap()
            .is_member(&principal("ada"))
    );
    assert_ordinary_writes_hit_history_limit(&inside_reserve, limit - 2);
    TestCase::<ArchiveChannel>::new()
        .given(inside_reserve.iter().cloned())
        .when(archive_cmd(limit - 2))
        .then_error(ChannelError::HistoryLimit);

    TestCase::<LeaveChannel>::new()
        .given(inside_reserve.iter().cloned())
        .when(leave_cmd(limit - 2, "ada"))
        .then([left("ada", limit - 1)]);
    let after_ada = with_event(inside_reserve.clone(), left("ada", limit - 1));
    TestCase::<LeaveChannel>::new()
        .given(after_ada.iter().cloned())
        .when(leave_cmd(limit - 1, "sol"))
        .then([left("sol", limit)]);
    let emptied = with_event(after_ada, left("sol", limit));
    let replayed = ChannelState::replay(&stream(), &emptied).unwrap();
    assert!(!replayed.is_member(&principal("ada")));
    assert!(!replayed.is_member(&principal("sol")));
    assert_eq!(replayed.snapshot().revision, Some(limit));
    assert_eq!(
        ChannelState::replay(
            &stream(),
            &with_event(inside_reserve, posted("ada", "overflow", limit + 1))
        ),
        Err(ChannelError::HistoryLimit)
    );
}

#[test]
fn history_limit_reserves_archive_while_open_then_allows_member_exit() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    // One caught-up member still needs leave + archive while open.
    let history = with_event(
        history_until(limit - 3, &["ada"]),
        cursor_advanced("ada", limit - 2, limit - 3),
    );
    TestCase::<PostToChannel>::new()
        .given(history.iter().cloned())
        .when(post_cmd(limit - 2, "crowding"))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<ArchiveChannel>::new()
        .given(history.iter().cloned())
        .when(archive_cmd(limit - 2))
        .then([archived(limit - 1)]);
    TestCase::<LeaveChannel>::new()
        .given(with_event(history, archived(limit - 1)).iter().cloned())
        .when(leave_cmd(limit - 1, "ada"))
        .then([left("ada", limit)]);
}

#[test]
fn post_admit_shares_capacity_decision_without_sealed_payload() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = history_until(last_post_rev, &["ada", "sol"]);
    let state = ChannelState::replay(&stream(), &at_reserve).unwrap();
    let expected = NonZeroU64::new(last_post_rev).unwrap();
    assert_eq!(
        PostToChannel::admit(&state, &stream(), expected),
        Err(ChannelError::HistoryLimit)
    );
    TestCase::<PostToChannel>::new()
        .given(at_reserve.iter().cloned())
        .when(post_cmd(last_post_rev, "crowding"))
        .then_error(ChannelError::HistoryLimit);
}

#[test]
fn rejoin_at_exit_reserve_cannot_trap_remaining_reader() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = history_until(last_post_rev, &["ada", "sol"]);
    TestCase::<LeaveChannel>::new()
        .given(at_reserve.iter().cloned())
        .when(leave_cmd(last_post_rev, "ada"))
        .then([left("ada", last_post_rev + 1)]);
    let after_leave = with_event(at_reserve, left("ada", last_post_rev + 1));

    // A rejoin (or any new join) would consume the slot sol still needs to catch up,
    // leave, and keep the open-channel archive reserve.
    TestCase::<JoinChannel>::new()
        .given(after_leave.iter().cloned())
        .when(join_cmd(last_post_rev + 1, "ada"))
        .then_error(ChannelError::HistoryLimit);
    TestCase::<JoinChannel>::new()
        .given(after_leave.iter().cloned())
        .when(join_cmd(last_post_rev + 1, "kit"))
        .then_error(ChannelError::HistoryLimit);

    TestCase::<AdvanceReaderCursor>::new()
        .given(after_leave.iter().cloned())
        .when(cursor_cmd(last_post_rev + 1, "sol", last_post_rev))
        .then([cursor_advanced("sol", last_post_rev + 2, last_post_rev)]);
    let after_sol = with_event(after_leave, cursor_advanced("sol", last_post_rev + 2, last_post_rev));
    TestCase::<LeaveChannel>::new()
        .given(after_sol.iter().cloned())
        .when(leave_cmd(last_post_rev + 2, "sol"))
        .then([left("sol", last_post_rev + 3)]);
    TestCase::<ArchiveChannel>::new()
        .given(with_event(after_sol, left("sol", last_post_rev + 3)).iter().cloned())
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

    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;

    // limit - revision alone would look like five free slots here; the two-reader exit
    // reserve exhausts posts instead.
    let at_reserve = history_until(last_post_rev, &["ada", "sol"]);
    let exhausted = ChannelState::replay(&stream(), &at_reserve).unwrap();
    assert_eq!(limit - exhausted.snapshot().revision.unwrap(), TWO_READER_EXIT_RESERVE);
    assert_post_admit_parity(&exhausted, last_post_rev, ChannelPostCapacity::Exhausted);

    let low_floor = history_until(last_post_rev - 1, &["ada", "sol"]);
    assert_post_admit_parity(
        &ChannelState::replay(&stream(), &low_floor).unwrap(),
        last_post_rev - 1,
        ChannelPostCapacity::Low,
    );

    let low_ceiling = history_until(last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX, &["ada", "sol"]);
    assert_post_admit_parity(
        &ChannelState::replay(&stream(), &low_ceiling).unwrap(),
        last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX,
        ChannelPostCapacity::Low,
    );

    let available = history_until(last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX - 1, &["ada", "sol"]);
    assert_post_admit_parity(
        &ChannelState::replay(&stream(), &available).unwrap(),
        last_post_rev - CHANNEL_POST_CAPACITY_LOW_MAX - 1,
        ChannelPostCapacity::Available,
    );
}

#[test]
fn post_capacity_tracks_leave_cursor_and_archive_near_limit() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    let last_post_rev = limit - TWO_READER_EXIT_RESERVE;
    let at_reserve = history_until(last_post_rev, &["ada", "sol"]);
    let exhausted = ChannelState::replay(&stream(), &at_reserve).unwrap();
    assert_post_admit_parity(&exhausted, last_post_rev, ChannelPostCapacity::Exhausted);

    // Catch-up alone does not free post slots: a new tip recreates the same catch-ups.
    let after_ada = with_event(
        at_reserve.clone(),
        cursor_advanced("ada", last_post_rev + 1, last_post_rev),
    );
    let after_both = with_event(after_ada, cursor_advanced("sol", last_post_rev + 2, last_post_rev));
    let caught_up = ChannelState::replay(&stream(), &after_both).unwrap();
    assert_post_admit_parity(&caught_up, last_post_rev + 2, ChannelPostCapacity::Exhausted);

    // One leave shrinks the exit reserve so a single post fits (Low), then Exhausted again.
    let after_leave = with_event(at_reserve.clone(), left("sol", last_post_rev + 1));
    let one_reader = ChannelState::replay(&stream(), &after_leave).unwrap();
    assert_post_admit_parity(&one_reader, last_post_rev + 1, ChannelPostCapacity::Low);
    let final_post = posted("ada", "freed", last_post_rev + 2);
    TestCase::<PostToChannel>::new()
        .given(after_leave.iter().cloned())
        .when(post_cmd(last_post_rev + 1, "freed"))
        .then([final_post.clone()]);
    let after_post = with_event(after_leave, final_post);
    assert_post_admit_parity(
        &ChannelState::replay(&stream(), &after_post).unwrap(),
        last_post_rev + 2,
        ChannelPostCapacity::Exhausted,
    );

    // Open-channel archive reports no post capacity; member exit still fits afterward.
    TestCase::<ArchiveChannel>::new()
        .given(at_reserve.iter().cloned())
        .when(archive_cmd(last_post_rev))
        .then([archived(last_post_rev + 1)]);
    let archived_open = with_event(at_reserve, archived(last_post_rev + 1));
    let archived_state = ChannelState::replay(&stream(), &archived_open).unwrap();
    assert!(archived_state.snapshot().archived);
    assert_eq!(archived_state.post_capacity(), None);
    TestCase::<LeaveChannel>::new()
        .given(archived_open.iter().cloned())
        .when(leave_cmd(last_post_rev + 1, "ada"))
        .then([left("ada", last_post_rev + 2)]);
}

#[test]
fn rejoin_with_capacity_starts_a_new_visibility_generation() {
    let limit = trogon_team::CHANNEL_HISTORY_LIMIT.get();
    // Headroom for leave → absent post → rejoin, while sol keeps catch-up, leave,
    // and the open-channel archive reserve.
    let tip = limit - 7;
    let base = history_until(tip, &["ada", "sol"]);
    TestCase::<LeaveChannel>::new()
        .given(base.iter().cloned())
        .when(leave_cmd(tip, "ada"))
        .then([left("ada", tip + 1)]);
    let after_leave = with_event(base, left("ada", tip + 1));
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
        .given(after_leave.iter().cloned())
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
    let after_absent_post = with_event(after_leave, while_away);

    TestCase::<JoinChannel>::new()
        .given(after_absent_post.iter().cloned())
        .when(join_cmd(tip + 2, "ada"))
        .then([joined("ada", tip + 3)]);
    let after_rejoin = with_event(after_absent_post, joined("ada", tip + 3));

    let state = ChannelState::replay(&stream(), &after_rejoin).unwrap();
    assert_eq!(state.join_revision(&principal("ada")), Some(tip + 3));
    assert_eq!(state.cursor(&principal("ada")), Some(tip + 3));
    assert!(state.posted(&MessageId::new(format!("m{tip}")).unwrap()).is_some());
    assert!(state.posted(&MessageId::new("while-away").unwrap()).is_some());
    assert!(!state.is_visible_to(&principal("ada"), tip));
    assert!(!state.is_visible_to(&principal("ada"), tip + 2));
    let visible = filter_visible_events(&state, &principal("ada"), &after_rejoin, None, 16).unwrap();
    assert!(visible.is_empty());
    let clamped = filter_visible_events(&state, &principal("ada"), &after_rejoin, Some(2), 16).unwrap();
    assert!(clamped.is_empty());

    // Sol still has catch-up and leave room after the rejoin consumed a slot.
    TestCase::<AdvanceReaderCursor>::new()
        .given(after_rejoin.iter().cloned())
        .when(cursor_cmd(tip + 3, "sol", tip + 2))
        .then([cursor_advanced("sol", tip + 4, tip + 2)]);
    let after_sol = with_event(after_rejoin, cursor_advanced("sol", tip + 4, tip + 2));
    TestCase::<LeaveChannel>::new()
        .given(after_sol.iter().cloned())
        .when(leave_cmd(tip + 4, "sol"))
        .then([left("sol", tip + 5)]);
    let after_sol_left = with_event(after_sol, left("sol", tip + 5));
    TestCase::<LeaveChannel>::new()
        .given(after_sol_left.iter().cloned())
        .when(leave_cmd(tip + 5, "ada"))
        .then([left("ada", tip + 6)]);
    TestCase::<ArchiveChannel>::new()
        .given(with_event(after_sol_left, left("ada", tip + 6)).iter().cloned())
        .when(archive_cmd(tip + 6))
        .then([archived(tip + 7)]);
}
