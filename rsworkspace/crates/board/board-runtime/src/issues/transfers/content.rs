//! Destination-local handoff of issue discussion, artifacts, and uploads.
//!
//! The source is fenced before its live thread and artifact subjects are read.
//! Events are staged in destination-local subjects, then replayed into the
//! destination's live subjects after the destination accepts the transfer.
//! Every append is a single-subject publish with an expected subject sequence.

use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    ErrorCode,
    context::PublishErrorKind,
    message::PublishMessage,
    stream::{LastRawMessageErrorKind, RawMessageErrorKind},
};
use board_domain::{issue_form::Upload, thread::ThreadEvent};
use trogon_decider::{EventData, EventDecode, EventEncode};
use trogon_decider_nats::{
    StreamSubject, TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE, record_stream_message, subject_current_position,
};
use trogon_decider_runtime::{EventDecodeOutcome, StreamEvent};
use trogon_std::{NowV7, UuidV7Generator};
use trogonai_proto::issues::v1;

use crate::{Store, constants::ORIGINAL_RECORDED_AT, issues::deletion::is_issue_fence};

use super::{
    constants::{ATTACHMENT_CONTENT_EVENT, CONTENT_EVENT, FENCE_EVENT},
    feed,
};

pub(crate) use super::errors::ContentError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentPhase {
    Prepared,
    Activating,
    Active,
    Discarded,
    Inactive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TransferContentState {
    pub transfer_id: String,
    pub revision: u64,
    pub phase: ContentPhase,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct PreparedTransferContent {
    pub transfer_id: String,
    pub issue_id: String,
    pub thread_events: u64,
    pub artifact_events: u64,
    pub form_uploads: u64,
    pub attachment_blobs: u64,
}

impl ContentPhase {
    fn to_proto(self) -> v1::TransferContentPhase {
        match self {
            Self::Prepared => v1::TransferContentPhase::Prepared,
            Self::Activating => v1::TransferContentPhase::Activating,
            Self::Active => v1::TransferContentPhase::Active,
            Self::Discarded => v1::TransferContentPhase::Discarded,
            Self::Inactive => v1::TransferContentPhase::Inactive,
        }
    }

    fn from_proto(value: &v1::TransferContentPhase) -> Result<Self> {
        match *value {
            v1::TransferContentPhase::Prepared => Ok(Self::Prepared),
            v1::TransferContentPhase::Activating => Ok(Self::Activating),
            v1::TransferContentPhase::Active => Ok(Self::Active),
            v1::TransferContentPhase::Discarded => Ok(Self::Discarded),
            v1::TransferContentPhase::Inactive => Ok(Self::Inactive),
            _ => Err(ContentError::InvalidState.into()),
        }
    }
}

impl TransferContentState {
    fn to_proto(&self) -> v1::TransferContentState {
        v1::TransferContentState {
            transfer_id: self.transfer_id.clone(),
            revision: self.revision,
            phase: self.phase.to_proto(),
        }
    }

    fn from_proto(value: v1::TransferContentState) -> Result<Self> {
        let phase = ContentPhase::from_proto(&value.phase)?;
        ensure!(
            !value.transfer_id.is_empty() && value.revision > 0,
            ContentError::InvalidState
        );
        Ok(Self {
            transfer_id: value.transfer_id,
            revision: value.revision,
            phase,
        })
    }
}

fn upload_to_proto(value: &Upload) -> v1::Upload {
    v1::Upload {
        name: value.name.clone(),
        content: value.content.clone(),
    }
}

fn upload_from_proto(value: v1::Upload) -> Upload {
    Upload {
        name: value.name,
        content: value.content,
    }
}

fn state_subject(board: &str, issue: &str) -> String {
    format!("trogonai.board.v1.events.{board}.transfer_content.{issue}")
}

fn thread_subject(board: &str, issue: &str) -> String {
    format!("trogonai.board.v1.events.{board}.thread.{issue}")
}

fn artifact_subject(board: &str, issue: &str) -> String {
    format!("trogonai.board.v1.events.{board}.artifacts.artifacts-{issue}")
}

fn stage_subject(board: &str, transfer_id: &str, family: &str) -> String {
    format!("trogonai.board.v1.events.{board}.transfer_stage.{transfer_id}.{family}")
}

fn attachments_subject(board: &str, issue: &str, transfer_id: &str) -> String {
    format!("trogonai.board.v1.events.{board}.issue_attachments.{issue}.{transfer_id}")
}

fn validate_transfer_id(transfer_id: &str) -> Result<()> {
    ensure!(
        !transfer_id.is_empty()
            && transfer_id.len() <= 128
            && transfer_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid transfer content identity"
    );
    Ok(())
}

struct ObservedContentState {
    state: Option<TransferContentState>,
    position: u64,
}

fn decode_record<T: EventDecode>(event: &StreamEvent) -> Result<Option<T>> {
    Ok(T::decode(EventData::new(&event.event.r#type, &event.event.content))?.into_decoded())
}

fn decode_required<T: EventDecode>(event: &StreamEvent) -> Result<T> {
    decode_record(event)?.context("unexpected transfer content record")
}

fn encode_record<T: EventEncode>(record: &T, event_type: &'static str) -> Result<PublishMessage> {
    let payload = record.encode()?;
    Ok(PublishMessage::build()
        .payload(payload.into())
        .header(TROGON_EVENT_TYPE, event_type))
}

async fn observe_content_state(
    stream: &async_nats::jetstream::stream::Stream,
    board: &str,
    issue: &str,
) -> Result<ObservedContentState> {
    let subject = state_subject(board, issue);
    match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(message) => {
            let position = message.sequence;
            let event = record_stream_message(message, subject)?;
            let state = TransferContentState::from_proto(decode_required(&event)?)?;
            Ok(ObservedContentState {
                state: Some(state),
                position,
            })
        }
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(ObservedContentState {
            state: None,
            position: 0,
        }),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn content_state(
    stream: &async_nats::jetstream::stream::Stream,
    board: &str,
    issue: &str,
) -> Result<Option<TransferContentState>> {
    Ok(observe_content_state(stream, board, issue).await?.state)
}

pub(crate) async fn local_issue_uploads(
    stream: &async_nats::jetstream::stream::Stream,
    board: &str,
    issue: &str,
) -> Result<Option<Vec<Upload>>> {
    let Some(state) = content_state(stream, board, issue).await? else {
        return Ok(None);
    };
    if !matches!(state.phase, ContentPhase::Activating | ContentPhase::Active) {
        return Ok(None);
    }
    let subject = attachments_subject(board, issue, &state.transfer_id);
    match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(message) => {
            let event = record_stream_message(message, subject)?;
            let record: v1::TransferContentUploads = decode_required(&event)?;
            ensure!(
                record.transfer_id == state.transfer_id && record.revision == state.revision,
                ContentError::Stale
            );
            Ok(Some(record.uploads.into_iter().map(upload_from_proto).collect()))
        }
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn read_stream_subject(
    stream: &async_nats::jetstream::stream::Stream,
    subject: &str,
) -> Result<Vec<StreamEvent>> {
    let mut from = 1;
    let mut events = Vec::new();
    loop {
        match stream.get_first_raw_message_by_subject(subject, from).await {
            Ok(message) => {
                from = message
                    .sequence
                    .checked_add(1)
                    .context("transfer content sequence overflow")?;
                events.push(record_stream_message(message, subject.to_owned())?);
            }
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(events),
            Err(error) => return Err(error.into()),
        }
    }
}

async fn read_subject(store: &Store, subject: &str) -> Result<Vec<StreamEvent>> {
    read_stream_subject(store.stream(), subject).await
}

async fn last_event(store: &Store, subject: &str) -> Result<Option<StreamEvent>> {
    match store.stream().get_last_raw_message_by_subject(subject).await {
        Ok(message) => Ok(Some(record_stream_message(message, subject.to_owned())?)),
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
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
            ensure!(!ack.duplicate, "duplicate transfer content event identity");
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
                "append suffix subject={subject} destination={} source={}",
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

async fn append_fence(store: &Store, subject: &str, transfer_id: &str) -> Result<()> {
    if let Some(last) = last_event(store, subject).await?
        && last.event.r#type == FENCE_EVENT
    {
        let fence: v1::TransferContentFence = decode_required(&last)?;
        if fence.transfer_id == transfer_id {
            return Ok(());
        }
    }
    let fence = v1::TransferContentFence {
        transfer_id: transfer_id.to_owned(),
    };
    publish_at_subject(store, subject, encode_record(&fence, FENCE_EVENT)?).await
}

#[cfg(test)]
mod state_write_test_hook;

async fn write_state_if(
    store: &Store,
    board: &str,
    issue: &str,
    expected: impl Fn(Option<&TransferContentState>) -> Result<bool>,
    next: &TransferContentState,
) -> Result<()> {
    let subject = state_subject(board, issue);
    let message = encode_record(&next.to_proto(), CONTENT_EVENT)?;
    #[cfg(test)]
    let mut first_observation = true;
    for _ in 0..32 {
        let observed = observe_content_state(store.stream(), board, issue).await?;
        #[cfg(test)]
        if first_observation
            && let Some(hook) = state_write_test_hook::get()
            && hook.issue == issue
        {
            hook.arrived.send(()).unwrap();
            hook.observed.wait().await;
            hook.release.acquire().await.unwrap().forget();
        }
        #[cfg(test)]
        {
            first_observation = false;
        }
        if !expected(observed.state.as_ref())? {
            return Err(ContentError::Stale.into());
        }
        if observed.state.as_ref() == Some(next) {
            return Ok(());
        }
        if try_publish_once(store, &subject, message.clone(), observed.position).await? {
            return Ok(());
        }
    }
    Err(ContentError::Busy.into())
}

async fn stage_events(
    destination: &Store,
    subject: &str,
    source: &[StreamEvent],
    destination_board: &str,
    transfer_id: &str,
) -> Result<()> {
    // A staging subject starts with a fence. This makes the first content
    // append use a nonzero expected subject sequence, which serializes
    // concurrent preparations of the same transfer.
    append_fence(destination, subject, transfer_id).await?;
    append_suffix(destination, subject, source, destination_board).await
}

async fn stage_uploads(
    destination: &Store,
    destination_board: &str,
    transfer_id: &str,
    revision: u64,
    uploads: &[Upload],
) -> Result<()> {
    let record = v1::TransferContentUploads {
        transfer_id: transfer_id.to_owned(),
        revision,
        uploads: uploads.iter().map(upload_to_proto).collect(),
    };
    let subject = stage_subject(destination_board, transfer_id, "uploads");
    if let Some(last) = last_event(destination, &subject).await? {
        let found: v1::TransferContentUploads = decode_required(&last)?;
        if found.transfer_id == record.transfer_id && found.revision == record.revision {
            return Ok(());
        }
    }
    publish_at_subject(destination, &subject, encode_record(&record, ATTACHMENT_CONTENT_EVENT)?).await
}

async fn staged_uploads(
    destination: &Store,
    destination_board: &str,
    transfer_id: &str,
    revision: u64,
) -> Result<Vec<Upload>> {
    let subject = stage_subject(destination_board, transfer_id, "uploads");
    let last = last_event(destination, &subject)
        .await?
        .ok_or(ContentError::NotPrepared)?;
    let record: v1::TransferContentUploads = decode_required(&last)?;
    ensure!(
        record.transfer_id == transfer_id && record.revision == revision,
        ContentError::Stale
    );
    Ok(record.uploads.into_iter().map(upload_from_proto).collect())
}

async fn staged_manifest(
    destination: &Store,
    destination_board: &str,
    issue: &str,
    transfer_id: &str,
    revision: u64,
) -> PreparedTransferContent {
    let thread_events = content_events(
        read_subject(destination, &stage_subject(destination_board, transfer_id, "thread"))
            .await
            .unwrap_or_default(),
    )
    .len() as u64;
    let artifact_events = content_events(
        read_subject(destination, &stage_subject(destination_board, transfer_id, "artifacts"))
            .await
            .unwrap_or_default(),
    )
    .len() as u64;
    let form_uploads = staged_uploads(destination, destination_board, transfer_id, revision)
        .await
        .map_or(0, |uploads| uploads.len() as u64);
    PreparedTransferContent {
        transfer_id: transfer_id.to_owned(),
        issue_id: issue.to_owned(),
        thread_events,
        artifact_events,
        form_uploads,
        attachment_blobs: 0,
    }
}

async fn read_source_uploads(source: &Store, source_board: &str, issue: &str) -> Result<Vec<Upload>> {
    if let Some(uploads) = local_issue_uploads(source.stream(), source_board, issue).await? {
        return Ok(uploads);
    }
    let subject = format!("trogonai.board.v1.events.{source_board}.issue.issues");
    for event in read_subject(source, &subject).await? {
        let EventDecodeOutcome::Decoded(ledger) =
            crate::issues::LedgerEvent::decode(EventData::new(&event.event.r#type, &event.event.content))?
        else {
            continue;
        };
        let Some(issue_event) = crate::issues::proto::decode_issue(&ledger)? else {
            continue;
        };
        if issue_event.issue.id == issue && issue_event.kind() == "issue.created" {
            return Ok(issue_event.uploads);
        }
    }
    Ok(Vec::new())
}

fn referenced_attachments(events: &[StreamEvent]) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for event in events {
        let EventDecodeOutcome::Decoded(event) = event.decode::<ThreadEvent>()? else {
            continue;
        };
        if let Some(content) = event.message().and_then(|message| message.content.as_option()) {
            ids.extend(content.attachments.iter().map(|attachment| attachment.id.clone()));
        }
    }
    Ok(ids)
}

impl Store {
    /// Fence source thread/artifact subjects before the source changes.
    pub(crate) async fn fence_transfer_content(
        &self,
        source_board: &str,
        issue_id: &str,
        transfer_id: &str,
    ) -> Result<()> {
        crate::board_id(source_board)?;
        crate::thread_id(issue_id)?;
        validate_transfer_id(transfer_id)?;
        let source = self.for_board(source_board).await?;
        let legacy_home = super::legacy_storage_home(source.stream(), source_board, issue_id).await?;
        let physical_board = legacy_home.as_deref().unwrap_or(source_board);
        append_fence(source, &thread_subject(physical_board, issue_id), transfer_id).await?;
        append_fence(source, &artifact_subject(physical_board, issue_id), transfer_id).await?;
        Ok(())
    }

    /// Stage source history and bytes in the destination store.
    pub(crate) async fn prepare_transfer_content(
        &self,
        source: &Store,
        source_board: &str,
        destination_board: &str,
        issue_id: &str,
        transfer_id: &str,
        revision: u64,
    ) -> Result<PreparedTransferContent> {
        crate::board_id(source_board)?;
        crate::board_id(destination_board)?;
        crate::thread_id(issue_id)?;
        validate_transfer_id(transfer_id)?;
        ensure!(source_board != destination_board, "transfer content boards match");
        let source = source.for_board(source_board).await?;
        let destination = self.for_board(destination_board).await?;

        if let Some(state) = content_state(destination.stream(), destination_board, issue_id).await?
            && state.transfer_id == transfer_id
            && state.revision == revision
        {
            match state.phase {
                ContentPhase::Active => {
                    return Ok(staged_manifest(destination, destination_board, issue_id, transfer_id, revision).await);
                }
                ContentPhase::Activating => {
                    let prepared =
                        staged_manifest(destination, destination_board, issue_id, transfer_id, revision).await;
                    feed::prepare_transfer_history(
                        destination,
                        source,
                        source_board,
                        destination_board,
                        issue_id,
                        transfer_id,
                        revision,
                    )
                    .await?;
                    return Ok(prepared);
                }
                ContentPhase::Prepared => {}
                ContentPhase::Discarded | ContentPhase::Inactive => {
                    return Err(ContentError::Stale.into());
                }
            }
        }

        // The source fence is the consistency point for the copy. Once it is
        // durable, stale source writers fail their subject-sequence check.
        let legacy_home = super::legacy_storage_home(source.stream(), source_board, issue_id).await?;
        let physical_board = legacy_home.as_deref().unwrap_or(source_board);
        append_fence(source, &thread_subject(physical_board, issue_id), transfer_id).await?;
        append_fence(source, &artifact_subject(physical_board, issue_id), transfer_id).await?;

        let next = TransferContentState {
            transfer_id: transfer_id.to_owned(),
            revision,
            phase: ContentPhase::Prepared,
        };
        write_state_if(
            destination,
            destination_board,
            issue_id,
            |current| match current {
                None => Ok(true),
                Some(state) if state.transfer_id == transfer_id && state.revision == revision => {
                    Ok(state.phase == ContentPhase::Prepared)
                }
                Some(state)
                    if state.revision < revision
                        || (state.revision == revision && state.transfer_id != transfer_id) =>
                {
                    Ok(matches!(
                        state.phase,
                        ContentPhase::Active | ContentPhase::Discarded | ContentPhase::Inactive
                    ))
                }
                Some(_) => Ok(false),
            },
            &next,
        )
        .await?;

        // Destination writers are fenced before live content is inspected.
        append_fence(destination, &thread_subject(destination_board, issue_id), transfer_id).await?;
        append_fence(destination, &artifact_subject(destination_board, issue_id), transfer_id).await?;

        let thread = content_events(read_subject(source, &thread_subject(physical_board, issue_id)).await?);
        let artifacts = content_events(read_subject(source, &artifact_subject(physical_board, issue_id)).await?);
        let live_thread =
            content_events(read_subject(destination, &thread_subject(destination_board, issue_id)).await?);
        let live_artifacts =
            content_events(read_subject(destination, &artifact_subject(destination_board, issue_id)).await?);
        ensure_prefix(&live_thread, &thread).context("prepare thread content")?;
        ensure_prefix(&live_artifacts, &artifacts).context("prepare artifact content")?;

        stage_events(
            destination,
            &stage_subject(destination_board, transfer_id, "thread"),
            &thread,
            destination_board,
            transfer_id,
        )
        .await?;
        stage_events(
            destination,
            &stage_subject(destination_board, transfer_id, "artifacts"),
            &artifacts,
            destination_board,
            transfer_id,
        )
        .await?;

        let uploads = read_source_uploads(source, physical_board, issue_id).await?;
        stage_uploads(destination, destination_board, transfer_id, revision, &uploads).await?;

        let mut attachment_blobs = 0;
        for id in referenced_attachments(&thread)? {
            if destination
                .copy_attachment_for_transfer(source, physical_board, destination_board, &id)
                .await?
            {
                attachment_blobs += 1;
            }
        }

        feed::prepare_transfer_history(
            destination,
            source,
            source_board,
            destination_board,
            issue_id,
            transfer_id,
            revision,
        )
        .await?;

        Ok(PreparedTransferContent {
            transfer_id: transfer_id.to_owned(),
            issue_id: issue_id.to_owned(),
            thread_events: thread.len() as u64,
            artifact_events: artifacts.len() as u64,
            form_uploads: uploads.len() as u64,
            attachment_blobs,
        })
    }

    /// Replay staged content into the destination's live subjects.
    pub(crate) async fn activate_transfer_content(
        &self,
        destination_board: &str,
        issue_id: &str,
        transfer_id: &str,
        revision: u64,
    ) -> Result<()> {
        crate::board_id(destination_board)?;
        crate::thread_id(issue_id)?;
        validate_transfer_id(transfer_id)?;
        let destination = self.for_board(destination_board).await?;
        let state = content_state(destination.stream(), destination_board, issue_id)
            .await?
            .ok_or(ContentError::NotPrepared)?;
        ensure!(
            state.transfer_id == transfer_id && state.revision == revision,
            ContentError::Stale
        );
        match state.phase {
            ContentPhase::Active => return Ok(()),
            ContentPhase::Prepared => {
                let activating = TransferContentState {
                    transfer_id: transfer_id.to_owned(),
                    revision,
                    phase: ContentPhase::Activating,
                };
                write_state_if(
                    destination,
                    destination_board,
                    issue_id,
                    |current| {
                        Ok(current.is_some_and(|state| {
                            state.transfer_id == transfer_id
                                && state.revision == revision
                                && state.phase == ContentPhase::Prepared
                        }))
                    },
                    &activating,
                )
                .await?;
            }
            ContentPhase::Activating => {}
            _ => return Err(ContentError::Stale.into()),
        }

        let thread =
            content_events(read_subject(destination, &stage_subject(destination_board, transfer_id, "thread")).await?);
        let artifacts = content_events(
            read_subject(destination, &stage_subject(destination_board, transfer_id, "artifacts")).await?,
        );
        append_suffix(
            destination,
            &thread_subject(destination_board, issue_id),
            &thread,
            destination_board,
        )
        .await
        .with_context(|| format!("activate thread content issue={issue_id} transfer={transfer_id}"))?;
        append_suffix(
            destination,
            &artifact_subject(destination_board, issue_id),
            &artifacts,
            destination_board,
        )
        .await
        .context("activate artifact content")?;

        let current = content_state(destination.stream(), destination_board, issue_id)
            .await?
            .ok_or(ContentError::NotPrepared)?;
        ensure!(
            current.transfer_id == transfer_id
                && current.revision == revision
                && current.phase == ContentPhase::Activating,
            ContentError::Stale
        );
        let uploads = staged_uploads(destination, destination_board, transfer_id, revision).await?;
        let record = v1::TransferContentUploads {
            transfer_id: transfer_id.to_owned(),
            revision,
            uploads: uploads.iter().map(upload_to_proto).collect(),
        };
        publish_at_subject(
            destination,
            &attachments_subject(destination_board, issue_id, transfer_id),
            encode_record(&record, ATTACHMENT_CONTENT_EVENT)?,
        )
        .await?;

        feed::activate_transfer_history(destination, destination_board, issue_id, transfer_id, revision).await?;

        let active = TransferContentState {
            transfer_id: transfer_id.to_owned(),
            revision,
            phase: ContentPhase::Active,
        };
        write_state_if(
            destination,
            destination_board,
            issue_id,
            |current| {
                Ok(current.is_some_and(|state| {
                    state.transfer_id == transfer_id
                        && state.revision == revision
                        && state.phase == ContentPhase::Activating
                }))
            },
            &active,
        )
        .await
    }

    /// Leave a rejected destination fenced without exposing staged content.
    pub(crate) async fn discard_transfer_content(
        &self,
        destination_board: &str,
        issue_id: &str,
        transfer_id: &str,
    ) -> Result<()> {
        crate::board_id(destination_board)?;
        crate::thread_id(issue_id)?;
        validate_transfer_id(transfer_id)?;
        let destination = self.for_board(destination_board).await?;
        let Some(current) = content_state(destination.stream(), destination_board, issue_id).await? else {
            return Ok(());
        };
        if current.transfer_id != transfer_id {
            return Ok(());
        }
        if current.phase == ContentPhase::Discarded {
            return Ok(());
        }
        ensure!(current.phase == ContentPhase::Prepared, ContentError::Stale);
        let discarded = TransferContentState {
            transfer_id: transfer_id.to_owned(),
            revision: current.revision,
            phase: ContentPhase::Discarded,
        };
        write_state_if(
            destination,
            destination_board,
            issue_id,
            |state| {
                Ok(
                    state
                        .is_some_and(|state| state.transfer_id == transfer_id && state.phase == ContentPhase::Prepared),
                )
            },
            &discarded,
        )
        .await
    }

    /// Retire source content after the source records departure.
    pub(crate) async fn retire_transfer_content(
        &self,
        source_board: &str,
        issue_id: &str,
        transfer_id: &str,
        revision: u64,
    ) -> Result<()> {
        crate::board_id(source_board)?;
        crate::thread_id(issue_id)?;
        validate_transfer_id(transfer_id)?;
        let source = self.for_board(source_board).await?;
        let current = content_state(source.stream(), source_board, issue_id).await?;
        if let Some(state) = &current {
            if state.revision > revision {
                return Ok(());
            }
            ensure!(
                state.revision < revision || state.transfer_id == transfer_id,
                ContentError::Stale
            );
        }
        let inactive = TransferContentState {
            transfer_id: transfer_id.to_owned(),
            revision,
            phase: ContentPhase::Inactive,
        };
        write_state_if(
            source,
            source_board,
            issue_id,
            |state| match state {
                None => Ok(true),
                Some(state) if state.revision > revision => Ok(false),
                Some(state) if state.revision == revision => Ok(state.transfer_id == transfer_id),
                Some(_) => Ok(true),
            },
            &inactive,
        )
        .await
    }
}

#[cfg(test)]
mod tests;
