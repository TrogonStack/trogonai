use std::{collections::BTreeMap, convert::Infallible, io};

use anyhow::Result;
use async_nats::jetstream::stream::RawMessageErrorKind;
use buffa::Message;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider::{
    Active, Decider, Decision, EventData, EventDecode, EventEncode, EventType, Evolve, Terminal, TerminalCheck,
    WritePrecondition,
};
use trogon_decider_nats::{StreamSubject, record_stream_message, subject_current_position};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, CommandError, CommandExecution, ConflictRetryLimit,
    DecisionError, EventIdentity, Headers, ReadFrom, ReadStreamRequest, ReadStreamResponse, StreamAppend, StreamEvent,
    StreamPosition, StreamRead, StreamWritePrecondition,
};
use trogonai_board_issues_proto::v1::TransferStageSeal;

use super::{
    constants::{STAGE_RECORD, STAGE_SEAL},
    errors::ContentError,
};
use crate::{
    Store,
    constants::ORIGINAL_RECORDED_AT,
    fences::is_issue_fence,
    relationship_graph::{FeedError, publish_guarded},
};

/// In-memory representation for comparing native staged events together with their envelope headers.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    kind: String,
    payload: Vec<u8>,
    headers: BTreeMap<String, String>,
}

impl Record {
    fn from_event(event: &StreamEvent) -> Self {
        Self {
            kind: event.event.r#type.clone(),
            payload: event.event.content.clone(),
            headers: event
                .event
                .headers
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), v.as_str().to_owned()))
                .collect(),
        }
    }
    fn for_copy(event: &StreamEvent, destination: &str) -> Self {
        let mut record = Self::from_event(event);
        if let Some(board) = record.headers.get_mut("board") {
            destination.clone_into(board);
        }
        if let Some(nanos) = event.recorded_at.timestamp_nanos_opt() {
            record
                .headers
                .entry(ORIGINAL_RECORDED_AT.into())
                .or_insert_with(|| nanos.to_string());
        }
        record
    }
    fn digest(&self) -> Result<[u8; 32], serde_json::Error> {
        let headers: Vec<_> = self
            .headers
            .iter()
            .filter(|(k, _)| k.as_str() != "board" && k.as_str() != ORIGINAL_RECORDED_AT)
            .collect();
        Ok(Sha256::digest(serde_json::to_vec(&(&self.kind, &self.payload, headers))?).into())
    }
}

impl EventIdentity for Record {}
impl EventType for Record {
    type Error = Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(STAGE_RECORD)
    }
}
impl EventEncode for Record {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}
impl EventDecode for Record {
    type Error = serde_json::Error;
    fn decode(data: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        serde_json::from_slice(data.payload).map(Some)
    }
}

#[derive(Default)]
struct Prefix {
    entries: Vec<[u8; 32]>,
    seal: Option<TransferStageSeal>,
    last_fence: Option<Vec<u8>>,
    deleted: bool,
}

#[derive(Debug, thiserror::Error)]
enum PrefixError {
    #[error("transfer content prefix differs")]
    Divergent,
    #[error("transfer content recorded")]
    Recorded,
    #[error(transparent)]
    Digest(#[from] serde_json::Error),
    #[error(transparent)]
    InvalidSeal(#[from] buffa::DecodeError),
}

fn seal_digest(entries: &[[u8; 32]]) -> Vec<u8> {
    let mut digest = Sha256::new();
    for entry in entries {
        digest.update(entry);
    }
    digest.finalize().to_vec()
}
impl Evolve<Record> for Prefix {
    type Error = PrefixError;
    fn evolve(self, record: &Record) -> Result<Self, PrefixError> {
        let mut state = self;
        state.deleted |= record.kind == "issue.deletion_fence";
        state.last_fence = (record.kind == super::constants::FENCE_EVENT).then(|| record.payload.clone());
        if record.kind == STAGE_SEAL {
            let seal = TransferStageSeal::decode_from_slice(&record.payload)?;
            if state.seal.is_some()
                || seal.count != state.entries.len() as u64
                || seal.digest != seal_digest(&state.entries)
            {
                return Err(PrefixError::Divergent);
            }
            state.seal = Some(seal);
        } else if !is_issue_fence(&record.kind) {
            if state.seal.is_some() {
                return Err(PrefixError::Divergent);
            }
            state.entries.push(record.digest()?);
        }
        Ok(state)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IssueTransferPrefixTerminalReason {
    Deleted,
}

impl Terminal for Prefix {
    type Reason = IssueTransferPrefixTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        state.deleted.then_some(IssueTransferPrefixTerminalReason::Deleted)
    }
}

struct AppendPrefix<'a> {
    subject: &'a str,
    records: &'a [Record],
    digests: &'a [[u8; 32]],
    seal: Option<&'a str>,
}
impl Decider for AppendPrefix<'_> {
    type State = Prefix;
    type Event = Record;
    type StreamId = str;
    type DecideError = PrefixError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        self.subject
    }
    fn decide(state: Active<Prefix>, command: &Self) -> Result<Decision<Self>, PrefixError> {
        if !command.digests.starts_with(&state.entries) {
            return Err(PrefixError::Divergent);
        }
        if let Some(record) = command.records.get(state.entries.len()) {
            if state.seal.is_some() {
                return Err(PrefixError::Divergent);
            }
            return Ok(Decision::event(record.clone()));
        }
        let Some(id) = command.seal else {
            return Err(PrefixError::Recorded);
        };
        let wanted = TransferStageSeal {
            transfer_id: id.into(),
            count: state.entries.len() as u64,
            digest: seal_digest(&state.entries),
        };
        if let Some(prior) = &state.seal {
            return Err(if prior == &wanted {
                PrefixError::Recorded
            } else {
                PrefixError::Divergent
            });
        }
        Ok(Decision::event(Record {
            kind: STAGE_SEAL.into(),
            payload: wanted.encode_to_vec(),
            headers: BTreeMap::new(),
        }))
    }
}

struct Journal<'a> {
    store: &'a Store,
    subject: StreamSubject,
}
impl StreamRead<str> for Journal<'_> {
    type Error = io::Error;
    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> io::Result<ReadStreamResponse> {
        self.read_stream_bounded(request, u64::MAX).await
    }
    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, str>,
        limit: u64,
    ) -> io::Result<ReadStreamResponse> {
        let current = subject_current_position(self.store.stream(), &self.subject)
            .await
            .map_err(io::Error::other)?;
        let mut response = ReadStreamResponse {
            current_position: current,
            events: Vec::new(),
        };
        let Some(last) = current else {
            return Ok(response);
        };
        let mut next = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(pos) => pos.as_u64(),
        };
        while next <= last.as_u64() && (response.events.len() as u64) < limit {
            let raw = match self
                .store
                .stream()
                .get_first_raw_message_by_subject(self.subject.as_str(), next)
                .await
            {
                Ok(record) if record.sequence <= last.as_u64() => record,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(io::Error::other(error)),
            };
            next = raw.sequence.saturating_add(1);
            let mut event = record_stream_message(raw, request.stream_id).map_err(io::Error::other)?;
            event.event.content = Record::from_event(&event).encode().map_err(io::Error::other)?;
            event.event.r#type = STAGE_RECORD.into();
            response.events.push(event);
        }
        Ok(response)
    }
}
impl StreamAppend<str> for Journal<'_> {
    type Error = FeedError;
    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, FeedError> {
        let [event] = request.events.as_slice() else {
            return Err(FeedError::EventCount(request.events.len()));
        };
        let record: Record = serde_json::from_slice(&event.content).map_err(|e| FeedError::Decode(e.to_string()))?;
        let mut native = event.clone();
        native.r#type = record.kind;
        native.content = record.payload;
        native.headers = Headers::from_entries(record.headers).map_err(|e| FeedError::Header(e.to_string()))?;
        let expected = match request.stream_write_precondition {
            StreamWritePrecondition::At(pos) => pos.as_u64(),
            StreamWritePrecondition::NoStream => 0,
            _ => return Err(FeedError::Conflict),
        };
        let position = publish_guarded(
            &self.store.js,
            self.subject.as_str().into(),
            &native,
            Some((self.subject.as_str(), expected)),
        )
        .await?;
        Ok(AppendStreamResponse {
            stream_position: StreamPosition::try_new(position)?,
        })
    }
    fn classify_append_failure(&self, error: &FeedError) -> AppendFailure {
        if matches!(error, FeedError::Conflict) {
            AppendFailure::WriteConflict
        } else {
            AppendFailure::Fatal
        }
    }
}

pub(super) async fn append_prefix(
    store: &Store,
    subject: &str,
    source: &[StreamEvent],
    destination: &str,
    seal: Option<&str>,
) -> Result<()> {
    let records: Vec<_> = source.iter().map(|e| Record::for_copy(e, destination)).collect();
    apply(store, subject, &records, seal).await
}
async fn apply(store: &Store, subject: &str, records: &[Record], seal: Option<&str>) -> Result<()> {
    let digests = records.iter().map(Record::digest).collect::<Result<Vec<_>, _>>()?;
    let journal = Journal {
        store,
        subject: StreamSubject::new(subject)?,
    };
    let command = AppendPrefix {
        subject,
        records,
        digests: &digests,
        seal,
    };
    loop {
        match CommandExecution::new(&journal, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
            .execute()
            .await
        {
            Ok(_) => continue,
            Err(CommandError::Decision(DecisionError::Rejected(PrefixError::Recorded))) => return Ok(()),
            Err(CommandError::Decision(
                DecisionError::Rejected(PrefixError::Divergent)
                | DecisionError::Terminal {
                    reason: IssueTransferPrefixTerminalReason::Deleted,
                    ..
                },
            )) => {
                return Err(ContentError::Collision.into());
            }
            Err(error) => return Err(error.into()),
        }
    }
}
pub(super) async fn upload_record(
    store: &Store,
    subject: &str,
    upload: &trogonai_board_issues_proto::v1::TransferContentUploads,
    seal: Option<&str>,
) -> Result<()> {
    apply(
        store,
        subject,
        &[Record {
            kind: super::constants::ATTACHMENT_CONTENT_EVENT.into(),
            payload: upload.encode_to_vec(),
            headers: BTreeMap::new(),
        }],
        seal,
    )
    .await
}

struct FencePrefix<'a> {
    subject: &'a str,
    transfer_id: &'a str,
}

impl Decider for FencePrefix<'_> {
    type State = Prefix;
    type Event = Record;
    type StreamId = str;
    type DecideError = PrefixError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        self.subject
    }
    fn decide(state: Active<Prefix>, cmd: &Self) -> Result<Decision<Self>, PrefixError> {
        let payload = trogonai_board_issues_proto::v1::TransferContentFence {
            transfer_id: cmd.transfer_id.into(),
        }
        .encode_to_vec();
        if state.last_fence.as_ref() == Some(&payload) {
            return Err(PrefixError::Recorded);
        }
        Ok(Decision::event(Record {
            kind: super::constants::FENCE_EVENT.into(),
            payload,
            headers: BTreeMap::new(),
        }))
    }
}

pub(super) async fn append_fence(store: &Store, subject: &str, transfer_id: &str) -> Result<()> {
    let journal = Journal {
        store,
        subject: StreamSubject::new(subject)?,
    };
    let command = FencePrefix { subject, transfer_id };
    match CommandExecution::new(&journal, &command)
        .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
        .execute()
        .await
    {
        Ok(_) | Err(CommandError::Decision(DecisionError::Rejected(PrefixError::Recorded))) => Ok(()),
        Err(CommandError::Decision(
            DecisionError::Rejected(PrefixError::Divergent)
            | DecisionError::Terminal {
                reason: IssueTransferPrefixTerminalReason::Deleted,
                ..
            },
        )) => Err(ContentError::Collision.into()),
        Err(error) => Err(error.into()),
    }
}
