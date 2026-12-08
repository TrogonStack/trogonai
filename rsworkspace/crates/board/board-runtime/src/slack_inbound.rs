//! Inbound Slack replies, queued per Board thread as an event-sourced stream.
//!
//! Each Board thread linked to a Slack thread owns one queue stream on its own
//! subject, `trogonai.board.v1.events.{board}.slack_inbound.{thread}`. Queue
//! order and capacity are per thread, so a per thread subject keeps every
//! append on one subject and only serializes replies that must be serialized
//! anyway. The process manager in [`Store::tick_slack_replies`] imports the
//! oldest reply of each thread and then records it as settled.

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    consumer::{DeliverPolicy, pull},
    kv,
    stream::RawMessageErrorKind,
};
use board_domain::{
    board::{ChannelPath, ConnectorSyncGrant, v1 as board_v1},
    slack_inbound::{
        ReceiveSlackReply, ReplyReceived, SettleOutcome, SettleSlackReply, SlackInboundEvent, SlackInboundState,
        slack_inbound_stream_id, v1,
    },
    thread::ThreadError,
    watcher::Owner,
};
use futures_util::StreamExt;
use serde::Deserialize as _;
use trogon_decider::{Decider, EventData, EventDecode, Evolve};
use trogon_decider_nats::{JetStreamStore, SnapshotStoreError, read_snapshot, record_stream_message};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DiscardAndReplaySnapshotFailure, FrequencySnapshot, Headers,
    Snapshots, TokioSnapshotTaskScheduler,
};
use trogon_nats::jetstream::not_found::is_get_key_value_not_found;

use crate::{
    InvalidRequest, Store,
    access::{AccessError, Caller, SlackRootImport},
    board_id,
    snapshot::PAGE,
};

pub use board_domain::slack_inbound::SlackInboundError;
pub use reply::SlackReply;

mod constants;
mod cursor;
mod legacy;
mod quarantine;
mod reply;
mod resolver;
mod scan;

use constants::{
    CONFLICT_RETRIES, CURSOR_KEY_PREFIX, LEGACY_BUCKET, LEGACY_DRAIN_ATTEMPTS, SCAN_IDLE, SCAN_LIMIT, SERVICE_ACTOR,
};
use cursor::InboundCursor;
use legacy::LegacyPending;
use quarantine::{LegacyEntry, QuarantineReason, Slot};
use resolver::InboundResolver;
use scan::ScanEntry;

/// What one process manager step did with the oldest reply of a thread.
enum Step {
    /// The reply left the queue.
    Settle(SettleOutcome, &'static str),
    /// The reply stays queued and is tried again on a later pass.
    Retry,
}

impl Store {
    fn slack_inbound_store(&self, board: &str) -> Result<JetStreamStore<InboundResolver>> {
        Ok(
            JetStreamStore::builder(self.js.clone(), self.stream.clone(), self.snapshots.clone())
                .with_subject_resolver(InboundResolver::new(board)?),
        )
    }

    /// Runs one queue command and returns the queue state after it. The outer
    /// error is a store failure, the inner one the queue's own answer.
    async fn run_slack_inbound<C>(
        &self,
        board: &str,
        actor: &str,
        command: &C,
    ) -> Result<Result<SlackInboundState, SlackInboundError>>
    where
        C: Decider<
                StreamId = str,
                State = SlackInboundState,
                Event = SlackInboundEvent,
                DecideError = SlackInboundError,
            > + Sync,
    {
        let store = self.slack_inbound_store(board)?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_headers(Headers::from_entries([("actor", actor)])?)
                .with_snapshot(Snapshots::new(&store, FrequencySnapshot::new(PAGE)))
                .with_task_runtime(TokioSnapshotTaskScheduler)
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
                .with_conflict_retry(ConflictRetryLimit::try_new(CONFLICT_RETRIES)?)
                .execute(),
        )
        .await;
        match result {
            Ok(executed) => Ok(Ok(executed.state)),
            Err(CommandError::Decide(error) | CommandError::Evolve(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn enqueue_slack_reply(&self, board: &str, caller: &Caller, reply: SlackReply) -> Result<()> {
        board_id(board)?;
        ensure!(
            ConnectorSyncGrant::valid_key(&reply.key)
                && reply
                    .author
                    .strip_prefix(&format!("{}:user:", reply.key))
                    .is_some_and(|author| !author.is_empty())
                && !reply.content.markdown.trim().is_empty()
                && reply.content.blocks.is_empty()
                && reply.content.attachments.is_empty(),
            InvalidRequest("invalid Slack reply import")
        );
        let (channel, state) = self
            .slack_reply_target(board, caller, &reply.thread, &reply.key, &reply.origin.thread)
            .await?;
        let linked = &state
            .root()
            .and_then(|root| root.slack_origin.as_option())
            .context(ThreadError::NoMessage)?
            .origin
            .as_option()
            .context(ThreadError::NoMessage)?;
        ensure!(
            reply.origin.channel == linked.channel
                && reply.origin.message != linked.message
                && !reply.origin.message.is_empty(),
            InvalidRequest("Slack reply origin does not match its root")
        );
        if reply.already_imported(&state) {
            return Ok(());
        }
        self.drain_legacy_slack_inbound(board).await?;
        let command = ReceiveSlackReply {
            stream_id: slack_inbound_stream_id(board, &reply.thread),
            received: ReplyReceived {
                id: ulid::Ulid::new().to_string(),
                reply: v1::SlackReply::from(&reply).into(),
                owner: board_v1::Owner::from(&caller.owner()).into(),
                channel: board_v1::ChannelPath::from(&channel).into(),
            },
            enforce_capacity: true,
        };
        match self.run_slack_inbound(board, &caller.actor(), &command).await? {
            Ok(_) | Err(SlackInboundError::AlreadyRecorded) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Runs one pass of the inbound Slack reply process manager on a Board.
    ///
    /// Each thread with queued replies gets its oldest reply imported or
    /// discarded, then settled. A crash between the import and the settle is
    /// safe: the next pass finds the reply already imported and only settles.
    pub async fn tick_slack_replies<A>(&self, board: &str, authenticate: A) -> Result<()>
    where
        A: AsyncFn(&Owner) -> Result<Option<Caller>>,
    {
        board_id(board)?;
        self.drain_legacy_slack_inbound(board).await?;
        let key = format!("{CURSOR_KEY_PREFIX}.{board}");
        let (revision, cursor) = InboundCursor::load(&self.snapshots, &key).await?;
        let (position, threads) = self.scan_slack_inbound(board, cursor).await?;
        let mut waiting = Vec::new();
        let mut error = None;
        for thread in threads {
            match self.step_slack_inbound(board, &thread, &authenticate).await {
                Ok(true) => waiting.push(thread),
                Ok(false) => {}
                Err(cause) => {
                    waiting.push(thread);
                    error = Some(cause);
                }
            }
        }
        InboundCursor {
            position,
            threads: waiting,
        }
        .save(&self.snapshots, &key, revision)
        .await?;
        error.map_or(Ok(()), Err)
    }

    /// Threads to visit: those still waiting at the cursor, then those with
    /// new queue events, each once and in first seen order.
    async fn scan_slack_inbound(&self, board: &str, cursor: InboundCursor) -> Result<(u64, Vec<String>)> {
        let InboundCursor {
            mut position,
            mut threads,
        } = cursor;
        let prefix = format!("trogonai.board.v1.events.{board}.slack_inbound.");
        let consumer = self
            .stream
            .create_consumer(pull::OrderedConfig {
                filter_subject: format!("{prefix}*"),
                headers_only: true,
                deliver_policy: DeliverPolicy::ByStartSequence {
                    start_sequence: position.checked_add(1).context("Slack inbound cursor exhausted")?,
                },
                ..Default::default()
            })
            .await?;
        let count = consumer.cached_info().num_pending.min(SCAN_LIMIT);
        if count == 0 {
            return Ok((position, threads));
        }
        let messages = consumer.messages().await?.map(|message| {
            let message = message?;
            let info = message
                .info()
                .map_err(|e| anyhow::anyhow!("invalid Slack inbound event metadata: {e}"))?;
            Ok(ScanEntry {
                subject: message.subject.to_string(),
                sequence: info.stream_sequence,
                pending: info.pending,
            })
        });
        for entry in scan::collect(messages, count, SCAN_IDLE).await? {
            let thread = entry
                .subject
                .strip_prefix(&prefix)
                .context("invalid Slack inbound subject")?;
            if !threads.iter().any(|known| known == thread) {
                threads.push(thread.to_owned());
            }
            position = entry.sequence;
        }
        Ok((position, threads))
    }

    async fn slack_inbound_state(&self, board: &str, thread: &str) -> Result<SlackInboundState> {
        let stream_id = slack_inbound_stream_id(board, thread);
        let subject = format!("trogonai.board.v1.events.{board}.slack_inbound.{thread}");
        let snapshot = match read_snapshot::<SlackInboundState, _>(&self.snapshots, &stream_id).await {
            Ok(snapshot) => snapshot,
            Err(SnapshotStoreError::Codec(_)) => None,
            Err(error) => return Err(error.into()),
        };
        let (mut position, mut state) = snapshot.map_or((0, SlackInboundState::default()), |snapshot| {
            (snapshot.position.as_u64(), snapshot.payload)
        });
        loop {
            let record = match self
                .stream
                .get_first_raw_message_by_subject(subject.as_str(), position + 1)
                .await
            {
                Ok(message) => message,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(state),
                Err(error) => return Err(error.into()),
            };
            position = record.sequence;
            let record = record_stream_message(record, &stream_id)?;
            let event = SlackInboundEvent::decode(EventData::new(&record.event.r#type, &record.event.content))?
                .into_decoded()
                .ok_or(SlackInboundError::Invalid("event"))?;
            state = state.evolve(&event)?;
        }
    }

    /// Handles the oldest queued reply of one thread. Returns whether the
    /// thread still has replies waiting.
    async fn step_slack_inbound<A>(&self, board: &str, thread: &str, authenticate: &A) -> Result<bool>
    where
        A: AsyncFn(&Owner) -> Result<Option<Caller>>,
    {
        let state = self.slack_inbound_state(board, thread).await?;
        let Some(item) = state.pending().first() else {
            return Ok(false);
        };
        let owner = Owner::try_from(item.owner.as_option().context("queued Slack reply lacks owner")?)?;
        let caller = authenticate(&owner).await?;
        let (outcome, reason) = match self
            .apply_queued_slack_reply(board, caller.as_ref(), &owner, item)
            .await?
        {
            Step::Settle(outcome, reason) => (outcome, reason),
            Step::Retry => return Ok(true),
        };
        let command = SettleSlackReply {
            stream_id: slack_inbound_stream_id(board, thread),
            id: item.id.clone(),
            outcome,
            reason: reason.to_owned(),
        };
        let settled = match self.run_slack_inbound(board, SERVICE_ACTOR, &command).await? {
            Ok(settled) => settled,
            Err(SlackInboundError::AlreadySettled) => self.slack_inbound_state(board, thread).await?,
            Err(error) => return Err(error.into()),
        };
        Ok(!settled.pending().is_empty())
    }

    async fn apply_queued_slack_reply(
        &self,
        board: &str,
        caller: Option<&Caller>,
        owner: &Owner,
        item: &ReplyReceived,
    ) -> Result<Step> {
        let Some(caller) = caller.filter(|caller| caller.owner() == *owner) else {
            return Ok(Step::Settle(SettleOutcome::SETTLE_OUTCOME_DISCARDED, "owner"));
        };
        let reply = SlackReply::try_from(item.reply.as_option().context("queued Slack reply lacks reply")?)?;
        let channel = ChannelPath::try_from(item.channel.as_option().context("queued Slack reply lacks channel")?)?;
        let state = match self
            .slack_reply_state(board, caller, &reply.thread, &channel, &reply.key, &reply.origin.thread)
            .await
        {
            Ok(state) => state,
            Err(error) => return settle_after_failure(error),
        };
        if reply.already_imported(&state) {
            return Ok(Step::Settle(SettleOutcome::SETTLE_OUTCOME_IMPORTED, ""));
        }
        let receipt_id = format!("inbound:{}", item.id);
        let result = Box::pin(self.import_slack_reply(
            board,
            caller,
            &reply.thread,
            SlackRootImport {
                channel: &channel,
                key: &reply.key,
                id: &receipt_id,
                external_thread: &reply.origin.thread,
                actor_profile: &reply.author,
                display: reply.display.clone(),
                content: reply.content.clone(),
                origin: Some(reply.origin.clone()),
                no_sync: true,
            },
        ))
        .await;
        match result {
            Ok(_) => Ok(Step::Settle(SettleOutcome::SETTLE_OUTCOME_IMPORTED, "")),
            Err(error) => settle_after_failure(error),
        }
    }

    /// Moves a Board's queue from the retired KV bucket into the queue
    /// streams, then deletes it. Safe to repeat and to race: each reply keeps
    /// its id and is recorded once by its Slack origin. Content that cannot be
    /// recorded is quarantined first, so it never blocks the other replies.
    async fn drain_legacy_slack_inbound(&self, board: &str) -> Result<()> {
        let Some(bucket) = self.legacy_slack_inbound_bucket().await? else {
            return Ok(());
        };
        for _ in 0..LEGACY_DRAIN_ATTEMPTS {
            let Some(entry) = bucket.entry(board).await? else {
                return Ok(());
            };
            if entry.operation != kv::Operation::Put {
                return Ok(());
            }
            let legacy = LegacyEntry {
                bucket,
                board,
                revision: entry.revision,
            };
            self.drain_legacy_entry(&legacy, &entry.value).await?;
            match bucket.delete_expect_revision(board, Some(entry.revision)).await {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => continue,
                Err(error) => return Err(error.into()),
            }
        }
        anyhow::bail!("the legacy Board Slack reply queue kept changing")
    }

    /// Records every item of one legacy entry, quarantining the ones that
    /// cannot be recorded. Store failures still fail, so the entry is kept
    /// and drained again later.
    async fn drain_legacy_entry(&self, legacy: &LegacyEntry<'_>, value: &[u8]) -> Result<()> {
        let items: Vec<serde_json::Value> = match serde_json::from_slice(value) {
            Ok(items) => items,
            Err(error) => {
                return legacy
                    .quarantine(Slot::Entry, QuarantineReason::Malformed, value.to_vec(), &error)
                    .await;
            }
        };
        for (index, raw) in items.into_iter().enumerate() {
            let slot = Slot::Item(index);
            let item = match LegacyPending::deserialize(&raw) {
                Ok(item) => item,
                Err(error) => {
                    legacy
                        .quarantine(slot, QuarantineReason::Malformed, serde_json::to_vec(&raw)?, &error)
                        .await?;
                    continue;
                }
            };
            if !crate::valid_id(&item.reply.thread, "thr-") {
                legacy
                    .quarantine(
                        slot,
                        QuarantineReason::InvalidThread,
                        serde_json::to_vec(&raw)?,
                        &item.reply.thread,
                    )
                    .await?;
                continue;
            }
            let command = ReceiveSlackReply {
                stream_id: slack_inbound_stream_id(legacy.board, &item.reply.thread),
                received: ReplyReceived::from(&item),
                enforce_capacity: false,
            };
            let (reason, error) = match self.run_slack_inbound(legacy.board, SERVICE_ACTOR, &command).await? {
                Ok(_) | Err(SlackInboundError::AlreadyRecorded) => continue,
                Err(error @ SlackInboundError::DuplicateId) => (QuarantineReason::DuplicateId, error),
                Err(error) => (QuarantineReason::Invalid, error),
            };
            legacy
                .quarantine(slot, reason, serde_json::to_vec(&raw)?, &error)
                .await?;
        }
        Ok(())
    }

    async fn legacy_slack_inbound_bucket(&self) -> Result<Option<&kv::Store>> {
        let bucket = self
            .slack_inbound
            .get_or_try_init(|| async {
                match self.js.get_key_value(LEGACY_BUCKET).await {
                    Ok(bucket) => anyhow::Ok(Some(bucket)),
                    Err(error) if is_get_key_value_not_found(&error) => Ok(None),
                    Err(error) => Err(error.into()),
                }
            })
            .await?;
        Ok(bucket.as_ref())
    }
}

fn settle_after_failure(error: anyhow::Error) -> Result<Step> {
    if error.is::<AccessError>() || error.is::<InvalidRequest>() {
        return Ok(Step::Settle(SettleOutcome::SETTLE_OUTCOME_DISCARDED, "access"));
    }
    match error.downcast_ref::<ThreadError>() {
        Some(ThreadError::NoMessage | ThreadError::NoThread | ThreadError::Deleted | ThreadError::Invalid(_)) => {
            Ok(Step::Settle(SettleOutcome::SETTLE_OUTCOME_DISCARDED, "thread"))
        }
        Some(ThreadError::Locked | ThreadError::MessageExists) => Ok(Step::Retry),
        _ => Err(error),
    }
}
