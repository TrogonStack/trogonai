#![allow(clippy::unwrap_used)]

use std::num::NonZeroU64;

use trogon_decider::{Decider, TestCase, WritePrecondition};
use trogon_team::{
    AdvanceReaderCursor, ArchiveChannel, ChannelError, ChannelEvent, ChannelPrincipal, ChannelScope, ChannelState,
    ChannelStreamId, CreateChannel, IdempotencyKey, JoinChannel, LeaveChannel, MessageId, MessagePosted, PostToChannel,
    SealedPayloadRef, filter_visible_events,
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
