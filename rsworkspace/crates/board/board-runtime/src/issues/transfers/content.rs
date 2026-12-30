//! Destination-local handoff of issue discussion, artifacts, and uploads.
//!
//! The source is fenced before its live thread and artifact subjects are read.
//! Events are staged in destination-local subjects, then replayed into the
//! destination's live subjects after the destination accepts the transfer.
//! Every append is a single-subject publish with an expected subject sequence.

mod lifecycle;

use crate::Family;
use board_domain::artifact::{ArtifactError, fence::ChangeTransferFence};
use std::collections::BTreeSet;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::{LastRawMessageErrorKind, RawMessageErrorKind};
use board_domain::{issue_form::Upload, thread::ThreadEvent};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::record_stream_message;
use trogon_decider_runtime::{EventDecodeOutcome, StreamEvent};
use trogonai_board_issues_proto::v1;

use crate::{Store, constants::ORIGINAL_RECORDED_AT, issues::deletion::is_issue_fence};

use super::feed;

pub(crate) use super::errors::ContentError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentPhase {
    Staging,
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
            Self::Staging => v1::TransferContentPhase::Staging,
            Self::Prepared => v1::TransferContentPhase::Prepared,
            Self::Activating => v1::TransferContentPhase::Activating,
            Self::Active => v1::TransferContentPhase::Active,
            Self::Discarded => v1::TransferContentPhase::Discarded,
            Self::Inactive => v1::TransferContentPhase::Inactive,
        }
    }

    fn from_proto(value: &v1::TransferContentPhase) -> Result<Self> {
        match *value {
            v1::TransferContentPhase::Staging => Ok(Self::Staging),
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

fn thread_subject(board: &str, thread: &str) -> String {
    format!("trogonai.board.v1.events.{board}.thread.{thread}")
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

fn decode_record<T: EventDecode>(event: &StreamEvent) -> Result<Option<T>> {
    Ok(T::decode(EventData::new(&event.event.r#type, &event.event.content))?.into_decoded())
}

fn decode_required<T: EventDecode>(event: &StreamEvent) -> Result<T> {
    decode_record(event)?.context("unexpected transfer content record")
}

pub(crate) async fn content_state(
    stream: &async_nats::jetstream::stream::Stream,
    board: &str,
    issue: &str,
) -> Result<Option<TransferContentState>> {
    let subject = state_subject(board, issue);
    match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(message) => {
            let event = record_stream_message(message, subject)?;
            decode_required::<super::lifecycle_event::LifecycleEvent>(&event)?
                .effective()
                .map(TransferContentState::from_proto)
                .transpose()
        }
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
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

#[cfg(test)]
mod state_write_test_hook;

async fn stage_events(
    destination: &Store,
    subject: &str,
    source: &[StreamEvent],
    destination_board: &str,
    transfer_id: &str,
) -> Result<()> {
    super::stage::append_prefix(destination, subject, source, destination_board, Some(transfer_id)).await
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
    super::stage::upload_record(destination, &subject, &record, Some(transfer_id)).await
}

async fn staged_uploads(
    destination: &Store,
    destination_board: &str,
    transfer_id: &str,
    revision: u64,
) -> Result<Vec<Upload>> {
    let subject = stage_subject(destination_board, transfer_id, "uploads");
    let last = content_events(read_subject(destination, &subject).await?)
        .pop()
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
) -> Result<PreparedTransferContent> {
    let thread_events = content_events(
        read_subject(destination, &stage_subject(destination_board, transfer_id, "thread")).await?,
    )
    .len() as u64;
    let artifact_events =
        content_events(read_subject(destination, &stage_subject(destination_board, transfer_id, "artifacts")).await?)
            .len() as u64;
    let form_uploads = staged_uploads(destination, destination_board, transfer_id, revision)
        .await?
        .len() as u64;
    Ok(PreparedTransferContent {
        transfer_id: transfer_id.to_owned(),
        issue_id: issue.to_owned(),
        thread_events,
        artifact_events,
        form_uploads,
        attachment_blobs: 0,
    })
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

/// A provider file has no Board blob; its reference travels inside the thread event itself.
fn is_provider_file(attachment: &trogonai_board_threads_proto::threads::v1::Attachment) -> bool {
    matches!(
        attachment.source,
        Some(trogonai_board_threads_proto::threads::v1::__buffa::oneof::attachment::Source::Provider(_))
    )
}

fn referenced_attachments(events: &[StreamEvent]) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for event in events {
        let EventDecodeOutcome::Decoded(event) = event.decode::<ThreadEvent>()? else {
            continue;
        };
        if let Some(content) = event.message().and_then(|message| message.content.as_option()) {
            ids.extend(
                content
                    .attachments
                    .iter()
                    .filter(|attachment| !is_provider_file(attachment))
                    .map(|attachment| attachment.id.clone()),
            );
        }
    }
    Ok(ids)
}

impl Store {
    pub(super) async fn transfer_artifact_fence(
        &self,
        board: &str,
        issue: &str,
        transfer: &str,
        release: bool,
    ) -> Result<()> {
        let aggregate = self.aggregate(board, Family::TransferArtifacts)?;
        let stream = format!("artifacts-{issue}");
        let command = ChangeTransferFence {
            stream: &stream,
            issue,
            transfer,
            actor: "transfer",
            release,
        };
        match CommandExecution::new(&aggregate, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
            .execute()
            .await
        {
            Ok(_) | Err(CommandError::Decide(ArtifactError::AlreadyFenced)) => Ok(()),
            Err(CommandError::Decide(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    /// Fence source thread/artifact subjects before the source changes.
    pub(crate) async fn fence_transfer_content(
        &self,
        source_board: &str,
        issue_id: &str,
        transfer_id: &str,
    ) -> Result<()> {
        crate::board_id(source_board)?;
        let thread_id = crate::issues::discussion_id(issue_id)?;
        validate_transfer_id(transfer_id)?;
        let source = self.for_board(source_board).await?;
        super::stage::append_fence(source, &thread_subject(source_board, &thread_id), transfer_id).await?;
        source
            .transfer_artifact_fence(source_board, issue_id, transfer_id, false)
            .await?;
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
        let thread_id = crate::issues::discussion_id(issue_id)?;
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
                    return staged_manifest(destination, destination_board, issue_id, transfer_id, revision).await;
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
                    return prepared;
                }
                ContentPhase::Prepared | ContentPhase::Staging => {}
                ContentPhase::Discarded | ContentPhase::Inactive => {
                    return Err(ContentError::Stale.into());
                }
            }
        }

        // The source fence is the consistency point for the copy. Once it is
        // durable, stale source writers fail their subject-sequence check.
        super::stage::append_fence(source, &thread_subject(source_board, &thread_id), transfer_id).await?;
        source
            .transfer_artifact_fence(source_board, issue_id, transfer_id, false)
            .await?;

        let staging = TransferContentState {
            transfer_id: transfer_id.into(),
            revision,
            phase: ContentPhase::Staging,
        };
        lifecycle::change_phase(destination, destination_board, issue_id, &staging).await?;
        // Destination writers are fenced before live content is inspected.
        super::stage::append_fence(destination, &thread_subject(destination_board, &thread_id), transfer_id).await?;
        super::stage::append_fence(destination, &artifact_subject(destination_board, issue_id), transfer_id).await?;

        let thread = content_events(read_subject(source, &thread_subject(source_board, &thread_id)).await?);
        let artifacts = content_events(read_subject(source, &artifact_subject(source_board, issue_id)).await?);
        let live_thread =
            content_events(read_subject(destination, &thread_subject(destination_board, &thread_id)).await?);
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

        let uploads = read_source_uploads(source, source_board, issue_id).await?;
        stage_uploads(destination, destination_board, transfer_id, revision, &uploads).await?;

        let mut attachment_blobs = 0;
        for id in referenced_attachments(&thread)? {
            if destination
                .copy_attachment_for_transfer(source, source_board, destination_board, &id)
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

        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::StagesSealed)?;
        let next = TransferContentState {
            transfer_id: transfer_id.to_owned(),
            revision,
            phase: ContentPhase::Prepared,
        };
        lifecycle::change_phase(destination, destination_board, issue_id, &next).await?;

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
        let thread_id = crate::issues::discussion_id(issue_id)?;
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
                lifecycle::change_phase(destination, destination_board, issue_id, &activating).await?;
            }
            ContentPhase::Activating => {}
            _ => return Err(ContentError::Stale.into()),
        }

        let thread =
            content_events(read_subject(destination, &stage_subject(destination_board, transfer_id, "thread")).await?);
        let artifacts = content_events(
            read_subject(destination, &stage_subject(destination_board, transfer_id, "artifacts")).await?,
        );
        super::stage::append_prefix(
            destination,
            &thread_subject(destination_board, &thread_id),
            &thread,
            destination_board,
            None,
        )
        .await
        .with_context(|| format!("activate thread content issue={issue_id} transfer={transfer_id}"))?;
        super::stage::append_prefix(
            destination,
            &artifact_subject(destination_board, issue_id),
            &artifacts,
            destination_board,
            None,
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
        super::stage::upload_record(
            destination,
            &attachments_subject(destination_board, issue_id, transfer_id),
            &record,
            None,
        )
        .await?;

        feed::activate_transfer_history(destination, destination_board, issue_id, transfer_id, revision).await?;

        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::ContentCopied)?;
        let active = TransferContentState {
            transfer_id: transfer_id.to_owned(),
            revision,
            phase: ContentPhase::Active,
        };
        lifecycle::change_phase(destination, destination_board, issue_id, &active).await
    }

    /// Leave a rejected destination fenced without exposing staged content.
    pub(crate) async fn discard_transfer_content(
        &self,
        destination_board: &str,
        issue_id: &str,
        transfer_id: &str,
    ) -> Result<()> {
        crate::board_id(destination_board)?;
        crate::issues::issue_id(issue_id)?;
        validate_transfer_id(transfer_id)?;
        let destination = self.for_board(destination_board).await?;
        lifecycle::cancel(destination, destination_board, issue_id, transfer_id).await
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
        crate::issues::issue_id(issue_id)?;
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
        lifecycle::change_phase(source, source_board, issue_id, &inactive).await
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "test-support"))]
mod artifact_races_tests;
