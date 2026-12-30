//! Destination-local feed history for transferred issues.
//!
//! Issue events are staged before the destination decision and become visible
//! only when the existing content handoff is active. They are never appended
//! to the destination IssueBook's live subject. This module deliberately
//! depends only on the transfer protobufs, not on the content handoff module.

use super::lifecycle_event::LifecycleEvent;
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::{LastRawMessageErrorKind, RawMessageErrorKind};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_nats::record_stream_message;
use trogon_decider_runtime::{EventDecodeOutcome, StreamEvent};
use trogonai_board_issues_proto::v1;

use super::{TransferEvent, errors::ContentError};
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
            let kind = message
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("missing lifecycle event type")?;
            let Some(state) = LifecycleEvent::decode(EventData::new(kind.as_str(), &message.payload))?
                .into_decoded()
                .context("unknown lifecycle event")?
                .effective()
            else {
                return Ok(None);
            };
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

fn content_events(events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    events
        .into_iter()
        .filter(|event| !is_issue_fence(&event.event.r#type))
        .collect()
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
    _revision: u64,
) -> Result<u64> {
    crate::board_id(source_board)?;
    crate::board_id(destination_board)?;
    crate::issues::issue_id(issue_id)?;
    validate_transfer_id(transfer_id)?;
    ensure!(source_board != destination_board, "transfer feed boards match");
    let source_events = source_events(source, source_board, issue_id).await?;
    let subject = stage_subject(destination_board, transfer_id, issue_id);
    super::stage::append_prefix(
        destination,
        &subject,
        &source_events,
        destination_board,
        Some(transfer_id),
    )
    .await?;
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
    crate::issues::issue_id(issue_id)?;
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
