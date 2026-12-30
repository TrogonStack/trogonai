#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use trogon_decider::{
    Decider, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, TestCase, WritePrecondition,
};
use trogon_team::{
    CHANNEL_HISTORY_LIMIT, CHANNEL_RECOVERY_LIMIT, ChannelArchived, ChannelError, ChannelEvent, ChannelPrincipal,
    ChannelRecoveryAction, ChannelRecoveryEvent, ChannelRecoveryId, ChannelRecoveryState, ChannelRotated, ChannelScope,
    ChannelState, ChannelStateSnapshot, ChannelStreamId, MemberLeft, MessageId, PostedMeta, ReaderCursorAdvanced,
    RecoverChannel, SealedPayloadRef,
};

fn scope() -> ChannelScope {
    ChannelScope::new("tenant-a", "project-a", "checkout", "reviews").unwrap()
}

fn stream() -> ChannelStreamId {
    ChannelStreamId::try_from(scope()).unwrap()
}

fn successor_stream(channel_id: &str) -> ChannelStreamId {
    ChannelStreamId::try_from(ChannelScope::new("tenant-a", "project-a", "checkout", channel_id).unwrap()).unwrap()
}

fn principal(value: &str) -> ChannelPrincipal {
    ChannelPrincipal::new(value).unwrap()
}

fn payload(tag: u8) -> SealedPayloadRef {
    SealedPayloadRef::new(format!("claims/{tag}"), [tag; 32]).unwrap()
}

fn limit() -> u64 {
    CHANNEL_HISTORY_LIMIT.get()
}

/// Frozen legacy channel: full history, two members, one unread tip post.
fn frozen_base(tip_post: u64) -> ChannelState {
    let limit = limit();
    assert_eq!(tip_post, limit);
    let mut members = BTreeMap::new();
    let mut cursors = BTreeMap::new();
    members.insert(principal("ada"), 2);
    members.insert(principal("sol"), 3);
    cursors.insert(principal("ada"), 2);
    cursors.insert(principal("sol"), 3);
    let mut posts = BTreeMap::new();
    posts.insert(
        MessageId::new("tip").unwrap(),
        PostedMeta {
            revision: tip_post,
            sender: principal("ada"),
            payload: payload(1),
        },
    );
    ChannelState::from(ChannelStateSnapshot {
        scope: Some(scope()),
        revision: Some(limit),
        archived: false,
        successor_channel_id: None,
        members,
        cursors,
        posts,
        dedup: BTreeMap::new(),
    })
}

fn recovery_id() -> ChannelRecoveryId {
    ChannelRecoveryId::new(stream())
}

fn expected(revision: u64) -> NonZeroU64 {
    NonZeroU64::new(revision).unwrap()
}

fn recover(base: ChannelState, revision: u64, action: ChannelRecoveryAction) -> RecoverChannel {
    RecoverChannel::new(stream(), base, expected(revision), action)
}

fn archived(revision: u64) -> ChannelRecoveryEvent {
    ChannelRecoveryEvent::Archived(ChannelArchived {
        scope: scope(),
        revision,
    })
}

fn rotated(revision: u64, successor: &str) -> ChannelRecoveryEvent {
    ChannelRecoveryEvent::Rotated(ChannelRotated {
        scope: scope(),
        revision,
        successor_channel_id: successor.into(),
    })
}

fn left(name: &str, revision: u64) -> ChannelRecoveryEvent {
    ChannelRecoveryEvent::Left(MemberLeft {
        scope: scope(),
        revision,
        principal: principal(name),
    })
}

fn advanced(name: &str, revision: u64, cursor: u64) -> ChannelRecoveryEvent {
    ChannelRecoveryEvent::CursorAdvanced(ReaderCursorAdvanced {
        scope: scope(),
        revision,
        principal: principal(name),
        cursor,
    })
}

#[test]
fn recovery_stream_id_prefixes_the_channel_key() {
    let id = recovery_id();
    assert_eq!(id.channel(), &stream());
    assert_eq!(id.as_ref(), format!("channel-recovery:{}", stream().as_ref()));
    assert_eq!(id.to_string(), id.as_ref());
    assert_eq!(CHANNEL_RECOVERY_LIMIT.get(), 8192);
    assert_eq!(RecoverChannel::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
}

#[test]
fn empty_recovery_state_starts_at_the_frozen_base_revision() {
    let state = ChannelRecoveryState::default();
    assert_eq!(state.revision(), limit());
}

#[test]
fn recovery_archive_leave_and_final_cursor_round_trip() {
    let base = frozen_base(limit());
    let tip = limit();
    TestCase::<RecoverChannel>::new()
        .given_no_history()
        .when(recover(
            base.clone(),
            tip,
            ChannelRecoveryAction::Advance(principal("ada"), tip),
        ))
        .then([advanced("ada", tip + 1, tip)]);

    let after_ada = [advanced("ada", tip + 1, tip)];
    TestCase::<RecoverChannel>::new()
        .given(after_ada.clone())
        .when(recover(
            base.clone(),
            tip + 1,
            ChannelRecoveryAction::Advance(principal("sol"), tip),
        ))
        .then([advanced("sol", tip + 2, tip)]);

    let after_both = [advanced("ada", tip + 1, tip), advanced("sol", tip + 2, tip)];
    TestCase::<RecoverChannel>::new()
        .given(after_both.clone())
        .when(recover(base.clone(), tip + 2, ChannelRecoveryAction::Archive))
        .then([archived(tip + 3)]);

    let after_archive = [
        advanced("ada", tip + 1, tip),
        advanced("sol", tip + 2, tip),
        archived(tip + 3),
    ];
    TestCase::<RecoverChannel>::new()
        .given(after_archive.clone())
        .when(recover(
            base.clone(),
            tip + 3,
            ChannelRecoveryAction::Leave(principal("ada")),
        ))
        .then([left("ada", tip + 4)]);
    TestCase::<RecoverChannel>::new()
        .given([
            advanced("ada", tip + 1, tip),
            advanced("sol", tip + 2, tip),
            archived(tip + 3),
            left("ada", tip + 4),
        ])
        .when(recover(
            base.clone(),
            tip + 4,
            ChannelRecoveryAction::Leave(principal("sol")),
        ))
        .then([left("sol", tip + 5)]);

    let projected = base
        .clone()
        .with_recovery(
            &stream(),
            &[
                advanced("ada", tip + 1, tip),
                advanced("sol", tip + 2, tip),
                archived(tip + 3),
                left("ada", tip + 4),
                left("sol", tip + 5),
            ],
        )
        .unwrap();
    assert!(projected.snapshot().archived);
    assert!(!projected.is_member(&principal("ada")));
    assert!(!projected.is_member(&principal("sol")));
    assert_eq!(projected.snapshot().revision, Some(tip + 5));
}

#[test]
fn recovery_rotate_records_successor_without_host_order_checks() {
    let base = frozen_base(limit());
    let tip = limit();
    TestCase::<RecoverChannel>::new()
        .given_no_history()
        .when(recover(
            base.clone(),
            tip,
            ChannelRecoveryAction::Rotate(successor_stream("reviews-2")),
        ))
        .then([rotated(tip + 1, "reviews-2")]);
    let projected = base.with_recovery(&stream(), &[rotated(tip + 1, "reviews-2")]).unwrap();
    assert!(projected.snapshot().archived);
    assert_eq!(projected.successor_channel_id(), Some("reviews-2"));
}

#[test]
fn admit_recovery_matches_commit_decisions() {
    let base = frozen_base(limit());
    let tip = limit();
    assert_eq!(
        base.admit_recovery(
            &stream(),
            expected(tip),
            &ChannelRecoveryAction::Advance(principal("ada"), tip)
        ),
        Ok(())
    );
    assert_eq!(
        base.admit_recovery(
            &stream(),
            expected(tip),
            &ChannelRecoveryAction::Advance(principal("ada"), tip - 1)
        ),
        Err(ChannelError::InvalidCursor)
    );
    assert_eq!(
        base.admit_recovery(&stream(), expected(tip - 1), &ChannelRecoveryAction::Archive),
        Err(ChannelError::StaleRevision)
    );
    let projected = base
        .clone()
        .with_recovery(&stream(), &[advanced("ada", tip + 1, tip)])
        .unwrap();
    assert_eq!(
        projected.admit_recovery(&stream(), expected(tip + 1), &ChannelRecoveryAction::Archive),
        Ok(())
    );
    TestCase::<RecoverChannel>::new()
        .given([advanced("ada", tip + 1, tip)])
        .when(recover(base, tip + 1, ChannelRecoveryAction::Archive))
        .then([archived(tip + 2)]);
}

#[test]
fn recovery_rejects_duplicate_exits_link_overwrites_and_partial_cursors() {
    let base = frozen_base(limit());
    let tip = limit();
    TestCase::<RecoverChannel>::new()
        .given_no_history()
        .when(recover(
            base.clone(),
            tip,
            ChannelRecoveryAction::Advance(principal("ada"), tip - 1),
        ))
        .then_error(ChannelError::InvalidCursor);
    TestCase::<RecoverChannel>::new()
        .given([advanced("ada", tip + 1, tip)])
        .when(recover(
            base.clone(),
            tip + 1,
            ChannelRecoveryAction::Advance(principal("ada"), tip),
        ))
        .then_error(ChannelError::InvalidCursor);
    TestCase::<RecoverChannel>::new()
        .given([left("ada", tip + 1)])
        .when(recover(
            base.clone(),
            tip + 1,
            ChannelRecoveryAction::Leave(principal("ada")),
        ))
        .then_error(ChannelError::NotMember);
    TestCase::<RecoverChannel>::new()
        .given([archived(tip + 1)])
        .when(recover(base.clone(), tip + 1, ChannelRecoveryAction::Archive))
        .then_error(ChannelError::Archived);
    TestCase::<RecoverChannel>::new()
        .given([rotated(tip + 1, "reviews-2")])
        .when(recover(
            base.clone(),
            tip + 1,
            ChannelRecoveryAction::Rotate(successor_stream("reviews-3")),
        ))
        .then_error(ChannelError::Archived);
    TestCase::<RecoverChannel>::new()
        .given_no_history()
        .when(recover(base.clone(), tip, ChannelRecoveryAction::Rotate(stream())))
        .then_error(ChannelError::InvalidSuccessor);
}

#[test]
fn recovery_rejects_cross_scope_events_and_non_frozen_bases() {
    let tip = limit();
    let base = frozen_base(tip);
    let foreign = ChannelScope::new("tenant-a", "project-a", "checkout", "other").unwrap();
    let foreign_stream = ChannelStreamId::try_from(foreign.clone()).unwrap();
    assert_eq!(
        base.clone().with_recovery(
            &stream(),
            &[ChannelRecoveryEvent::Archived(ChannelArchived {
                scope: foreign,
                revision: tip + 1,
            })]
        ),
        Err(ChannelError::WrongStream)
    );
    assert_eq!(
        base.clone().with_recovery(&foreign_stream, &[archived(tip + 1)]),
        Err(ChannelError::WrongStream)
    );

    let short = ChannelState::from(ChannelStateSnapshot {
        scope: Some(scope()),
        revision: Some(tip - 1),
        archived: false,
        successor_channel_id: None,
        members: BTreeMap::from([(principal("ada"), 2)]),
        cursors: BTreeMap::from([(principal("ada"), 2)]),
        posts: BTreeMap::new(),
        dedup: BTreeMap::new(),
    });
    assert_eq!(
        short.with_recovery(&stream(), &[archived(tip)]),
        Err(ChannelError::InvalidRevision)
    );
    TestCase::<RecoverChannel>::new()
        .given_no_history()
        .when(recover(
            ChannelState::from(ChannelStateSnapshot {
                scope: Some(scope()),
                revision: Some(tip - 1),
                archived: false,
                successor_channel_id: None,
                members: BTreeMap::from([(principal("ada"), 2)]),
                cursors: BTreeMap::from([(principal("ada"), 2)]),
                posts: BTreeMap::new(),
                dedup: BTreeMap::new(),
            }),
            tip - 1,
            ChannelRecoveryAction::Archive,
        ))
        .then_error(ChannelError::InvalidRevision);
}

#[test]
fn ordinary_replay_still_rejects_overflow_past_history_limit() {
    let tip = limit();
    let overflow = ChannelEvent::Archived(ChannelArchived {
        scope: scope(),
        revision: tip + 1,
    });
    // Ordinary ChannelEvent evolve still refuses past CHANNEL_HISTORY_LIMIT; recovery is separate.
    let at_limit = frozen_base(tip);
    assert_eq!(at_limit.evolve(&overflow), Err(ChannelError::HistoryLimit));
}

#[test]
fn recovery_event_codec_round_trip_and_type_mismatch() {
    let event = rotated(limit() + 1, "reviews-2");
    let encoded = event.encode().unwrap();
    let decoded = ChannelRecoveryEvent::decode(EventData::new(event.event_type().unwrap(), &encoded)).unwrap();
    assert!(matches!(decoded, EventDecodeOutcome::Decoded(value) if value == event));
    assert!(
        ChannelRecoveryEvent::decode(EventData::new(
            "trogonai.teams.channel.v1.recovery.ChannelArchived",
            &encoded
        ))
        .is_err()
    );
    assert!(
        ChannelRecoveryEvent::decode(EventData::new("trogonai.teams.channel.v1.ChannelRotated", &encoded)).is_err()
    );
}

#[test]
fn recovery_budget_fits_every_reader_and_closure() {
    let tip = limit();
    let mut base = frozen_base(tip).snapshot().clone();
    let mut events = Vec::new();
    for revision in 4..tip {
        let name = format!("reader-{revision}");
        base.members.insert(principal(&name), revision);
        base.cursors.insert(principal(&name), revision);
    }
    for member in base.members.keys() {
        events.push(advanced(member.as_str(), tip + events.len() as u64 + 1, tip));
        events.push(left(member.as_str(), tip + events.len() as u64 + 1));
    }
    let revision = tip + events.len() as u64;
    assert!(revision > CHANNEL_RECOVERY_LIMIT.get());
    let base = ChannelState::from(base);
    let result = base.clone().with_recovery(&stream(), &events);
    assert!(result.is_ok(), "every reader must be able to leave");
    let projected = result.unwrap();
    assert!(projected.snapshot().members.is_empty());
    TestCase::<RecoverChannel>::new()
        .given(events)
        .when(recover(base, revision, ChannelRecoveryAction::Archive))
        .then([archived(revision + 1)]);
}

#[test]
fn recovery_keeps_invalid_cursor_evidence_after_departure() {
    let tip = limit();
    let events = [advanced("ada", tip + 1, tip - 1), left("ada", tip + 2)];
    let base = frozen_base(tip);
    assert_eq!(
        base.clone().with_recovery(&stream(), &events),
        Err(ChannelError::InvalidCursor)
    );
    TestCase::<RecoverChannel>::new()
        .given(events)
        .when(recover(base, tip + 2, ChannelRecoveryAction::Archive))
        .then_error(ChannelError::InvalidCursor);
    let repeated = [advanced("ada", tip + 1, tip - 1), advanced("ada", tip + 2, tip)];
    assert_eq!(
        frozen_base(tip).with_recovery(&stream(), &repeated),
        Err(ChannelError::InvalidCursor)
    );
}

#[test]
fn recovery_replay_rejects_non_monotone_and_over_limit_histories() {
    let tip = limit();
    let maximum = tip + CHANNEL_RECOVERY_LIMIT.get();
    assert_eq!(
        ChannelRecoveryState::default().evolve(&archived(tip)),
        Err(ChannelError::InvalidRevision)
    );
    assert_eq!(
        ChannelRecoveryState::default()
            .evolve(&archived(tip + 1))
            .unwrap()
            .evolve(&archived(tip + 3)),
        Err(ChannelError::InvalidRevision)
    );
    assert_eq!(
        ChannelRecoveryState::default().evolve(&archived(maximum + 1)),
        Err(ChannelError::HistoryLimit)
    );
    let at_cap = ChannelState::from(ChannelStateSnapshot {
        scope: Some(scope()),
        revision: Some(maximum),
        archived: false,
        successor_channel_id: None,
        members: BTreeMap::from([(principal("ada"), 2)]),
        cursors: BTreeMap::from([(principal("ada"), 2)]),
        posts: BTreeMap::new(),
        dedup: BTreeMap::new(),
    });
    assert_eq!(
        at_cap.admit_recovery(&stream(), expected(maximum), &ChannelRecoveryAction::Archive),
        Err(ChannelError::HistoryLimit)
    );
}

#[test]
fn with_recovery_rejects_existing_base_archive_or_successor_overwrite() {
    let tip = limit();
    let archived_base = ChannelState::from(ChannelStateSnapshot {
        scope: Some(scope()),
        revision: Some(tip),
        archived: true,
        successor_channel_id: Some("reviews-2".into()),
        members: BTreeMap::from([(principal("ada"), 2)]),
        cursors: BTreeMap::from([(principal("ada"), 2)]),
        posts: BTreeMap::from([(
            MessageId::new("tip").unwrap(),
            PostedMeta {
                revision: tip,
                sender: principal("ada"),
                payload: payload(1),
            },
        )]),
        dedup: BTreeMap::new(),
    });
    assert_eq!(
        archived_base.clone().with_recovery(&stream(), &[archived(tip + 1)]),
        Err(ChannelError::Archived)
    );
    assert_eq!(
        archived_base.with_recovery(&stream(), &[rotated(tip + 1, "reviews-3")]),
        Err(ChannelError::Archived)
    );
    assert_eq!(
        frozen_base(tip).with_recovery(&stream(), &[left("ghost", tip + 1)]),
        Err(ChannelError::NotMember)
    );
}
