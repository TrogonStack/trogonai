//! Destination-local feed history for transferred issues.
//!
//! Issue events are staged before the destination decision and become visible
//! only when the existing content handoff is active. They are never appended
//! to the destination IssueBook's live subject. This module deliberately
//! depends only on the transfer protobufs, not on the content handoff module.

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    ErrorCode,
    context::PublishErrorKind,
    message::PublishMessage,
    stream::{LastRawMessageErrorKind, RawMessageErrorKind},
};
use buffa::Message;
use trogon_decider::{EventData, EventDecode, EventEncode};
use trogon_decider_nats::{
    StreamSubject, TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE, record_stream_message, subject_current_position,
};
use trogon_decider_runtime::{EventDecodeOutcome, StreamEvent};
use trogon_std::{NowV7, UuidV7Generator};
use trogonai_proto::issues::v1;

use super::{
    TransferEvent,
    constants::{FENCE_EVENT, ORIGINAL_RECORDED_AT},
    errors::ContentError,
};
use crate::{
    Store,
    issues::{LedgerEvent, deletion::is_issue_fence, proto},
};

pub(crate) fn stage_subject_filter(board: &str, issue: Option<&str>) -> String {
    match issue {
        Some(issue) => format!("trogonai.board.v1.events.{board}.transfer_stage.*.feed.{issue}"),
        None => format!("trogonai.board.v1.events.{board}.transfer_stage.*.feed.*"),
    }
}

pub(crate) fn stage_subject(board: &str, transfer_id: &str, issue: &str) -> String {
    format!("trogonai.board.v1.events.{board}.transfer_stage.{transfer_id}.feed.{issue}")
}

struct ContentCursor {
    transfer_id: String,
    revision: u64,
    phase: v1::TransferContentPhase,
}

async fn content_state(store: &Store, board: &str, issue: &str) -> Result<Option<ContentCursor>> {
    let subject = format!("trogonai.board.v1.events.{board}.transfer_content.{issue}");
    match store.stream().get_last_raw_message_by_subject(&subject).await {
        Ok(message) => {
            let state = v1::TransferContentState::decode_from_slice(&message.payload)?;
            Ok(Some(ContentCursor {
                transfer_id: state.transfer_id,
                revision: state.revision,
                phase: state.phase,
            }))
        }
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn validate_transfer_id(transfer_id: &str) -> Result<()> {
    ensure!(
        !transfer_id.is_empty()
            && transfer_id.len() <= 128
            && transfer_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid transfer feed identity"
    );
    Ok(())
}

async fn read_subject(store: &Store, subject: &str) -> Result<Vec<StreamEvent>> {
    let mut from = 1;
    let mut events = Vec::new();
    loop {
        match store.stream().get_first_raw_message_by_subject(subject, from).await {
            Ok(message) => {
                from = message
                    .sequence
                    .checked_add(1)
                    .context("transfer feed sequence overflow")?;
                events.push(record_stream_message(message, subject.to_owned())?);
            }
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(events),
            Err(error) => return Err(error.into()),
        }
    }
}

async fn last_event(store: &Store, subject: &str) -> Result<Option<StreamEvent>> {
    match store.stream().get_last_raw_message_by_subject(subject).await {
        Ok(message) => Ok(Some(record_stream_message(message, subject.to_owned())?)),
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn decode_required<T: EventDecode>(event: &StreamEvent) -> Result<T> {
    T::decode(EventData::new(&event.event.r#type, &event.event.content))?
        .into_decoded()
        .context("unexpected transfer feed record")
}

async fn subject_position(store: &Store, subject: &str) -> Result<u64> {
    let subject = StreamSubject::new(subject)?;
    Ok(subject_current_position(store.stream(), &subject)
        .await?
        .map_or(0, |position| position.as_u64()))
}

fn conflict(error: &async_nats::jetstream::context::PublishError) -> bool {
    error.kind() == PublishErrorKind::WrongLastSequence
        || std::error::Error::source(error)
            .and_then(|source| source.downcast_ref::<async_nats::jetstream::Error>())
            .is_some_and(|error| error.error_code() == ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT)
}

async fn try_publish_once(store: &Store, subject: &str, message: PublishMessage, position: u64) -> Result<bool> {
    let message = message
        .message_id(UuidV7Generator.now_v7().to_string())
        .expected_last_subject_sequence(position);
    match store.js.send_publish(subject.to_owned(), message).await?.await {
        Ok(ack) => {
            ensure!(!ack.duplicate, "duplicate transfer feed event identity");
            Ok(true)
        }
        Err(error) if conflict(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

async fn publish_at_subject(store: &Store, subject: &str, message: PublishMessage) -> Result<()> {
    for _ in 0..32 {
        let position = subject_position(store, subject).await?;
        if try_publish_once(store, subject, message.clone(), position).await? {
            return Ok(());
        }
    }
    Err(ContentError::Busy.into())
}

async fn append_fence(store: &Store, subject: &str, transfer_id: &str) -> Result<()> {
    if let Some(last) = last_event(store, subject).await?
        && last.event.r#type == FENCE_EVENT
    {
        let fence: v1::TransferContentFence = decode_required(&last)?;
        if fence.transfer_id == transfer_id {
            return Ok(());
        }
    }
    let payload = EventEncode::encode(&v1::TransferContentFence {
        transfer_id: transfer_id.to_owned(),
    })?;
    let message = PublishMessage::build()
        .payload(payload.into())
        .header(TROGON_EVENT_TYPE, FENCE_EVENT);
    publish_at_subject(store, subject, message).await
}

fn event_message(event: &StreamEvent, destination_board: &str) -> PublishMessage {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(TROGON_EVENT_TYPE, event.event.r#type.as_str());
    for (name, value) in event.event.headers.iter() {
        let value = if name.as_str() == "board" {
            destination_board
        } else {
            value.as_str()
        };
        headers.insert(format!("{TROGON_EVENT_HEADER_PREFIX}{}", name.as_str()), value);
    }
    if event.event.headers.get_str(ORIGINAL_RECORDED_AT).is_none()
        && let Some(nanos) = event.recorded_at.timestamp_nanos_opt()
    {
        headers.insert(
            format!("{TROGON_EVENT_HEADER_PREFIX}{ORIGINAL_RECORDED_AT}"),
            nanos.to_string(),
        );
    }
    PublishMessage::build()
        .payload(event.event.content.clone().into())
        .headers(headers)
}

fn content_events(events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    events
        .into_iter()
        .filter(|event| !is_issue_fence(&event.event.r#type))
        .collect()
}

fn comparable_headers(event: &StreamEvent) -> Vec<(&str, &str)> {
    event
        .event
        .headers
        .iter()
        .filter(|(name, _)| {
            let name = name.as_str();
            name != "board" && name != ORIGINAL_RECORDED_AT
        })
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

fn same_event(left: &StreamEvent, right: &StreamEvent) -> bool {
    left.event.r#type == right.event.r#type
        && left.event.content == right.event.content
        && comparable_headers(left) == comparable_headers(right)
}

fn ensure_prefix(destination: &[StreamEvent], source: &[StreamEvent]) -> Result<()> {
    ensure!(destination.len() <= source.len(), ContentError::Collision);
    ensure!(
        destination
            .iter()
            .zip(source)
            .all(|(left, right)| same_event(left, right)),
        ContentError::Collision
    );
    Ok(())
}

async fn append_suffix(store: &Store, subject: &str, source: &[StreamEvent], destination_board: &str) -> Result<()> {
    let mut conflicts = 0;
    loop {
        let before = subject_position(store, subject).await?;
        let destination = content_events(read_subject(store, subject).await?);
        ensure_prefix(&destination, source).with_context(|| {
            format!(
                "append transfer feed subject={subject} destination={} source={}",
                destination.len(),
                source.len()
            )
        })?;
        if destination.len() == source.len() {
            return Ok(());
        }
        let next = &source[destination.len()];
        let position = subject_position(store, subject).await?;
        if position != before {
            conflicts += 1;
            ensure!(conflicts < 64, ContentError::Busy);
            continue;
        }
        if try_publish_once(store, subject, event_message(next, destination_board), position).await? {
            conflicts = 0;
            continue;
        }
        conflicts += 1;
        ensure!(conflicts < 64, ContentError::Busy);
    }
}

async fn stage_events(
    destination: &Store,
    subject: &str,
    source: &[StreamEvent],
    destination_board: &str,
    transfer_id: &str,
) -> Result<()> {
    // The fence makes the first history append use a nonzero expected subject
    // sequence, serializing concurrent preparations of the same transfer.
    append_fence(destination, subject, transfer_id).await?;
    append_suffix(destination, subject, source, destination_board).await
}

fn current_feed_event(event: &StreamEvent, issue_id: &str, revision: u64) -> Result<Option<StreamEvent>> {
    let EventDecodeOutcome::Decoded(ledger) =
        <LedgerEvent as EventDecode>::decode(EventData::new(&event.event.r#type, &event.event.content))?
    else {
        return Ok(None);
    };
    if let Some(issue) = proto::decode_issue(&ledger)? {
        return Ok((issue.issue.id == issue_id && issue.issue.revision >= revision).then(|| event.clone()));
    }
    let is_current_arrival = matches!(
        proto::decode_transfer(&ledger)?,
        Some(TransferEvent::Arrived { transfer, issue })
            if issue.id == issue_id && transfer.receipt.revision >= revision
    );
    Ok(is_current_arrival.then(|| event.clone()))
}

async fn source_events(source: &Store, source_board: &str, issue_id: &str) -> Result<Vec<StreamEvent>> {
    let state = content_state(source, source_board, issue_id).await?;
    let (history_transfer, revision) = match state {
        Some(state)
            if matches!(
                state.phase,
                v1::TransferContentPhase::Active | v1::TransferContentPhase::Activating
            ) =>
        {
            (Some(state.transfer_id), state.revision)
        }
        _ => (None, 0),
    };
    let mut events = Vec::new();
    if let Some(transfer_id) = history_transfer {
        events.extend(content_events(
            read_subject(source, &stage_subject(source_board, &transfer_id, issue_id)).await?,
        ));
    }
    let live = read_subject(source, &format!("trogonai.board.v1.events.{source_board}.issue.issues")).await?;
    for event in live {
        if let Some(event) = current_feed_event(&event, issue_id, revision)? {
            events.push(event);
        }
    }
    Ok(events)
}

pub(crate) async fn prepare_transfer_history(
    destination: &Store,
    source: &Store,
    source_board: &str,
    destination_board: &str,
    issue_id: &str,
    transfer_id: &str,
    revision: u64,
) -> Result<u64> {
    crate::board_id(source_board)?;
    crate::board_id(destination_board)?;
    crate::thread_id(issue_id)?;
    validate_transfer_id(transfer_id)?;
    ensure!(source_board != destination_board, "transfer feed boards match");
    let state = content_state(destination, destination_board, issue_id)
        .await?
        .ok_or(ContentError::NotPrepared)?;
    ensure!(
        state.transfer_id == transfer_id && state.revision == revision,
        ContentError::Stale
    );
    let source_events = source_events(source, source_board, issue_id).await?;
    let subject = stage_subject(destination_board, transfer_id, issue_id);
    stage_events(destination, &subject, &source_events, destination_board, transfer_id).await?;
    Ok(source_events.len() as u64)
}

pub(crate) async fn activate_transfer_history(
    destination: &Store,
    destination_board: &str,
    issue_id: &str,
    transfer_id: &str,
    revision: u64,
) -> Result<()> {
    crate::board_id(destination_board)?;
    crate::thread_id(issue_id)?;
    validate_transfer_id(transfer_id)?;
    let state = content_state(destination, destination_board, issue_id)
        .await?
        .ok_or(ContentError::NotPrepared)?;
    ensure!(
        state.transfer_id == transfer_id && state.revision == revision,
        ContentError::Stale
    );
    ensure!(
        matches!(
            state.phase,
            v1::TransferContentPhase::Activating | v1::TransferContentPhase::Active
        ),
        ContentError::Stale
    );
    let subject = stage_subject(destination_board, transfer_id, issue_id);
    match destination.stream().get_last_raw_message_by_subject(&subject).await {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Err(ContentError::NotPrepared.into()),
        Err(error) => Err(error.into()),
    }
}
