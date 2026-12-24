mod legacy_thread;
mod relationships;
use crate::issue_relationships::{BoardCallers, OneBoard};
use board_domain::issue_relationships::{GRAPH_ID, RelationshipEvent};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    Message,
    consumer::{DeliverPolicy, pull},
};
use board_domain::{
    board::{
        AccessContext, BoardEvent, BoardEventCase, ChannelPath, ConnectorSourceChange, ConnectorSyncGrant, Permission,
    },
    filter::LabelFilter,
    thread::{ThreadEvent, ThreadState},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::{TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE};

use crate::{
    Store,
    access::WORKFLOW_REPOSITORY_HEADER,
    board_id,
    issues::{LedgerEvent, transfers::feed::stage_subject_filter},
    stream_probe::has_next,
    thread_id,
};

pub use crate::cursor::Cursor;

pub use board_domain::filter::EventFilter;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeedEvent {
    pub watcher_origin: Option<String>,
    pub actor: Option<String>,
    pub cursor: Cursor,
    pub event: FeedPayload,
}

#[derive(Clone, Debug, Default)]
pub struct IssueFeedFacts {
    pub assignees: Vec<String>,
    pub title: String,
    pub body: String,
    pub silent_mentions: Vec<String>,
    pub work: Option<crate::issues::work::LinkedWork>,
}

impl IssueFeedFacts {
    fn from_issue(issue: &board_domain::issue::Issue, work: Option<crate::issues::work::LinkedWork>) -> Self {
        Self {
            assignees: issue.data.assignees.iter().cloned().collect(),
            title: issue.data.title.clone(),
            body: issue.data.body.clone(),
            silent_mentions: issue.silent_mentions.iter().cloned().collect(),
            work,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "aggregate", content = "event", rename_all = "snake_case")]
pub enum FeedPayload {
    Board(#[serde(with = "board_domain::board::legacy_json")] BoardEvent),
    Artifact {
        issue: String,
        channel: board_domain::board::ChannelPath,
        number: u64,
        revision: u64,
        kind: String,
    },
    IssueMetadata {
        id: String,
        revision: u64,
    },
    DuplicateRelationship {
        thread: String,
        channel: board_domain::board::ChannelPath,
        source: String,
        canonical: String,
        kind: String,
    },
    IssueRelationship {
        thread: String,
        channel: board_domain::board::ChannelPath,
        #[serde(with = "board_domain::issue_relationships::legacy_json")]
        change: board_domain::issue_relationships::RelationshipEvent,
    },
    Issue {
        id: String,
        number: u64,
        revision: u64,
        channel: board_domain::board::ChannelPath,
        kind: String,
        #[serde(skip)]
        facts: Box<IssueFeedFacts>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_change: Option<Box<board_domain::issue_status::StatusChange>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_status: Option<board_domain::issue_status::StatusDescriptor>,
    },
    Thread(#[serde(with = "legacy_thread")] Box<ThreadEvent>),
    Schedule {
        id: String,
        channel: board_domain::board::ChannelPath,
        kind: String,
    },
}

impl FeedPayload {
    pub fn kind(&self) -> &str {
        match self {
            Self::Board(event) => event.kind(),
            Self::Artifact { kind, .. }
            | Self::Issue { kind, .. }
            | Self::DuplicateRelationship { kind, .. }
            | Self::Schedule { kind, .. } => kind,
            Self::IssueMetadata { .. } => "issue.metadata_changed",
            Self::IssueRelationship { change, .. } => change.kind(),
            Self::Thread(event) => event.kind(),
        }
    }
}

#[derive(Clone)]
pub struct ScannedEvent {
    pub position: u64,
    pub recorded_at: chrono::DateTime<chrono::Utc>,
    pub kind: String,
    pub workflow_repository_id: Option<String>,
    pub visible: Option<FeedEvent>,
}

pub struct FeedPage<'a> {
    pub after: Option<&'a Cursor>,
    pub limit: usize,
}

pub struct RecentFeedPage<'a> {
    pub limit: usize,
    pub message_filter: Option<&'a RecentMessageFilter>,
}

pub struct RecentMessageFilter {
    text: Option<String>,
    labels: Vec<LabelFilter>,
    now_ms: u64,
}

impl RecentMessageFilter {
    pub fn new(text: Option<&str>, labels: Vec<LabelFilter>) -> Self {
        Self {
            text: text.filter(|text| !text.is_empty()).map(str::to_lowercase),
            labels,
            now_ms: u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
        }
    }

    fn hydrate(&self, state: &ThreadState, event: &mut ThreadEvent) -> bool {
        let Some(root) = state.root() else {
            return false;
        };
        let Some(message_id) = event.message().map(|message| message.id.clone()) else {
            return false;
        };
        let Some(message) = state.message(&message_id) else {
            return false;
        };
        let Some(content) = message.content.as_option() else {
            return false;
        };
        let task_state = state.task().map(|task| task.queue_state_at(self.now_ms));
        if self
            .text
            .as_ref()
            .is_some_and(|needle| !content.markdown.to_lowercase().contains(needle))
            || !self
                .labels
                .iter()
                .all(|label| label.matches_in_thread(root, message, task_state))
        {
            return false;
        }
        event.message = message.clone().into();
        if root.is_deleted() {
            event.root_labels = Default::default();
        } else {
            event.root_labels = root.labels.clone();
        }
        true
    }
}

pub struct Feed<'a> {
    store: &'a Store,
}

struct RecentWindow {
    tail: Tail,
    upper: u64,
    pending: u64,
}

struct Selection {
    filter: EventFilter,
    subjects: Vec<String>,
}

#[derive(Clone, Copy)]
struct OpenOptions {
    scoped: bool,
    include_history: bool,
}

impl RecentWindow {
    async fn next(&mut self) -> Result<Option<(u64, Message)>> {
        if self.pending == 0 {
            return Ok(None);
        }
        self.pending -= 1;
        let record = self
            .tail
            .messages
            .next()
            .await
            .context("ordered Board consumer ended")??;
        let position = record
            .info()
            .map_err(|error| anyhow::anyhow!("invalid JetStream delivery metadata: {error}"))?
            .stream_sequence;
        Ok((position <= self.upper).then_some((position, record)))
    }
}

impl<'a> Feed<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    async fn open(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
        initial: DeliverPolicy,
        options: OpenOptions,
    ) -> Result<(Tail, u64)> {
        Box::pin(self.open_consumer(board, caller, after, filter, initial, options)).await
    }

    async fn open_consumer(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
        initial: DeliverPolicy,
        options: OpenOptions,
    ) -> Result<(Tail, u64)> {
        let selection = self.select(board, caller, filter, options).await?;
        let deliver_policy = match after {
            Some(cursor) => DeliverPolicy::ByStartSequence {
                start_sequence: cursor.next_sequence(board)?,
            },
            None => initial,
        };
        self.consume(board, caller, selection, deliver_policy).await
    }

    /// The subjects that can hold events `filter` selects, with its thread id resolved.
    async fn select(
        &self,
        board: &str,
        caller: &AccessContext,
        filter: &EventFilter,
        options: OpenOptions,
    ) -> Result<Selection> {
        board_id(board)?;
        let mut filter = filter.clone();
        let mut subjects = if let Some(id) = &mut filter.thread {
            *id = Box::pin(self.store.resolve_thread_id(board, caller, id)).await?;
            thread_id(id)?;
            vec![
                format!("trogonai.board.v1.events.*.thread.{id}"),
                format!(
                    "trogonai.board.v1.events.*.artifacts.artifacts-{}",
                    crate::issues::issue_for_thread(id)?
                ),
            ]
        } else {
            vec![
                format!("trogonai.board.v1.events.{board}.board.>"),
                format!("trogonai.board.v1.events.{board}.schedule.>"),
                "trogonai.board.v1.events.*.thread.*".into(),
                "trogonai.board.v1.events.*.artifacts.*".into(),
            ]
        };
        subjects.push("trogonai.board.v1.events.*.issue.issues".into());
        subjects.push(format!(
            "trogonai.board.v1.events.{}.issue_relationships.relationships",
            if options.scoped { "*" } else { board }
        ));
        if options.include_history {
            subjects.push(stage_subject_filter(
                board,
                filter
                    .thread
                    .as_deref()
                    .and_then(board_domain::board::thread_issue_id)
                    .as_deref(),
            ));
        }
        Ok(Selection { filter, subjects })
    }

    async fn consume(
        &self,
        board: &str,
        caller: &AccessContext,
        Selection { filter, subjects }: Selection,
        deliver_policy: DeliverPolicy,
    ) -> Result<(Tail, u64)> {
        let consumer = self
            .store
            .stream()
            .create_consumer(pull::OrderedConfig {
                filter_subjects: subjects,
                deliver_policy,
                ..Default::default()
            })
            .await?;
        let pending = consumer.cached_info().num_pending;
        let messages = consumer.messages().await?;
        Ok((
            Tail {
                messages,
                view: Visibility {
                    store: self.store.clone(),
                    board: board.to_owned(),
                    caller: caller.clone(),
                    filter,
                },
            },
            pending,
        ))
    }

    pub async fn event_at<F, Fut>(
        &self,
        board: &str,
        caller: &AccessContext,
        cursor: &Cursor,
        mut authenticate: F,
        remote: &impl BoardCallers,
    ) -> Result<Option<FeedEvent>>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        let sequence = cursor.next_sequence(board)? - 1;
        let filter = EventFilter {
            include_bookkeeping: true,
            ..Default::default()
        };
        let (mut tail, pending) = self
            .open(
                board,
                caller,
                None,
                &filter,
                DeliverPolicy::ByStartSequence {
                    start_sequence: sequence,
                },
                OpenOptions {
                    scoped: true,
                    include_history: true,
                },
            )
            .await?;
        if pending == 0 {
            return Ok(None);
        }
        let record = tail.next_record_authorized(&mut authenticate, Some(remote)).await?;
        Ok(record.filter(|event| event.cursor == *cursor))
    }

    pub async fn read(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
        limit: usize,
    ) -> Result<Vec<FeedEvent>> {
        ensure!(limit > 0, "read limit must be positive");
        let (mut tail, pending) = self
            .open(
                board,
                caller,
                after,
                filter,
                DeliverPolicy::All,
                OpenOptions {
                    scoped: false,
                    include_history: true,
                },
            )
            .await?;
        let mut result = Vec::new();
        for _ in 0..pending {
            if let Some(item) = tail.next_record().await? {
                result.push(item);
            }
            if result.len() == limit {
                break;
            }
        }
        Ok(result)
    }

    /// Read a bounded number of raw records and retain the scan position even for hidden events.
    pub async fn scan_page(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
        limit: usize,
    ) -> Result<Vec<ScannedEvent>> {
        let (mut tail, pending) = self
            .open(
                board,
                caller,
                after,
                filter,
                DeliverPolicy::All,
                OpenOptions {
                    scoped: false,
                    include_history: true,
                },
            )
            .await?;
        let mut events = Vec::new();
        for _ in 0..pending.min(limit as u64) {
            let record = tail.messages.next().await.context("ordered Board consumer ended")??;
            events.push(tail.view.scan_record(record, caller).await?);
        }
        Ok(events)
    }

    pub(crate) async fn scan_for_watcher<A>(
        &self,
        board: &str,
        caller: &AccessContext,
        after: &Cursor,
        filter: &EventFilter,
        authenticate: A,
    ) -> Result<(Option<Cursor>, Option<FeedEvent>)>
    where
        A: AsyncFn() -> Result<Option<AccessContext>>,
    {
        let options = OpenOptions {
            scoped: false,
            include_history: false,
        };
        let selection = Box::pin(self.select(board, caller, filter, options)).await?;
        let start_sequence = after.next_sequence(board)?;
        if !has_next(self.store.stream(), &selection.subjects, start_sequence).await? {
            return Ok((None, None));
        }
        let deliver_policy = DeliverPolicy::ByStartSequence { start_sequence };
        let (mut tail, pending) = Box::pin(self.consume(board, caller, selection, deliver_policy)).await?;
        let mut last = None;
        for _ in 0..pending.min(128) {
            let message = tail.messages.next().await.context("watcher consumer ended")??;
            let seq = message
                .info()
                .map_err(|e| anyhow::anyhow!("invalid watcher delivery metadata: {e}"))?
                .stream_sequence;
            last = Some(Cursor::at(board, seq));
            if tail.view.visible(message.clone(), caller).await?.is_some() {
                // Recheck the selected record after the backlog scan. Membership and redaction
                // may have changed while earlier records were being filtered.
                let Some(current) = authenticate().await? else {
                    return Ok((None, None));
                };
                return Ok((last, tail.view.visible(message, &current).await?));
            }
        }
        Ok((last, None))
    }

    pub async fn read_authorized<F, Fut>(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
        limit: usize,
        authenticate: F,
    ) -> Result<Vec<FeedEvent>>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        self.read_scoped(
            board,
            caller,
            FeedPage { after, limit },
            filter,
            authenticate,
            None::<&OneBoard<'_>>,
        )
        .await
    }

    pub async fn read_scoped<F, Fut>(
        &self,
        board: &str,
        caller: &AccessContext,
        page: FeedPage<'_>,
        filter: &EventFilter,
        mut authenticate: F,
        remote: Option<&impl BoardCallers>,
    ) -> Result<Vec<FeedEvent>>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        ensure!(page.limit > 0, "read limit must be positive");
        let (mut tail, pending) = self
            .open(
                board,
                caller,
                page.after,
                filter,
                DeliverPolicy::All,
                OpenOptions {
                    scoped: remote.is_some(),
                    include_history: true,
                },
            )
            .await?;
        let mut result = Vec::new();
        for _ in 0..pending {
            if let Some(item) = tail.next_record_authorized(&mut authenticate, remote).await? {
                result.push(item);
            }
            if result.len() == page.limit {
                break;
            }
        }
        Ok(result)
    }

    pub async fn read_recent_scoped<F, Fut>(
        &self,
        board: &str,
        caller: &AccessContext,
        filter: &EventFilter,
        page: RecentFeedPage<'_>,
        mut authenticate: F,
        remote: Option<&impl BoardCallers>,
    ) -> Result<Vec<FeedEvent>>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        ensure!(page.limit > 0, "read limit must be positive");
        let mut events = VecDeque::new();
        for bounds in self.recent_bounds(2_000).await? {
            let mut records = self
                .open_recent_window(board, caller, filter, bounds, remote.is_some(), true)
                .await?;
            let remaining = page.limit - events.len();
            let mut window = VecDeque::new();
            while let Some((_, record)) = records.next().await? {
                if let Some(event) = records
                    .tail
                    .view
                    .visible_authorized(record, &mut authenticate, remote, page.message_filter)
                    .await?
                {
                    if window.len() == remaining {
                        window.pop_front();
                    }
                    window.push_back(event);
                }
            }
            window.append(&mut events);
            events = window;
            if events.len() == page.limit {
                break;
            }
        }
        Ok(events.into())
    }

    async fn recent_bounds(&self, mut width: u64) -> Result<impl Iterator<Item = (u64, u64)>> {
        let state = self.store.stream().get_info().await?.state;
        let earliest = state.first_sequence.saturating_sub(1);
        let mut upper = state.last_sequence;

        // Ordered consumers scan forward within each progressively older window.
        Ok(std::iter::from_fn(move || {
            if upper <= earliest {
                return None;
            }
            let lower = upper.saturating_sub(width).max(earliest);
            let bounds = (lower, upper);
            upper = lower;
            width = width.saturating_mul(2);
            Some(bounds)
        }))
    }

    async fn open_recent_window(
        &self,
        board: &str,
        caller: &AccessContext,
        filter: &EventFilter,
        (lower, upper): (u64, u64),
        scoped: bool,
        include_history: bool,
    ) -> Result<RecentWindow> {
        let after = (lower > 0).then(|| Cursor::at(board, lower));
        let (tail, pending) = self
            .open(
                board,
                caller,
                after.as_ref(),
                filter,
                DeliverPolicy::All,
                OpenOptions {
                    scoped,
                    include_history,
                },
            )
            .await?;
        Ok(RecentWindow { tail, upper, pending })
    }

    pub async fn channel_activity<F, Fut>(
        &self,
        board: &str,
        caller: &AccessContext,
        channels: &[String],
        mut authenticate: F,
    ) -> Result<BTreeMap<String, u64>>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        let mut latest = BTreeMap::new();
        if channels.is_empty() {
            return Ok(latest);
        }
        let mut missing: BTreeSet<_> = channels.iter().map(String::as_str).collect();
        let filter = EventFilter {
            kinds: ["message.posted".into(), "task.created".into()].into(),
            ..Default::default()
        };
        for bounds in self.recent_bounds(128).await? {
            let mut records = self
                .open_recent_window(board, caller, &filter, bounds, false, false)
                .await?;
            let mut window = BTreeMap::new();
            while let Some((position, record)) = records.next().await? {
                if let Some(FeedEvent {
                    event: FeedPayload::Thread(event),
                    ..
                }) = records
                    .tail
                    .view
                    .visible_authorized(record, &mut authenticate, None::<&OneBoard<'_>>, None)
                    .await?
                    && !event.message.is_deleted()
                    && missing.contains(event.channel.as_str())
                {
                    window.insert(event.channel, position);
                }
            }
            missing.retain(|channel| !window.contains_key(*channel));
            latest.extend(window);
            if missing.is_empty() {
                break;
            }
        }
        Ok(latest)
    }

    pub async fn tail(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
    ) -> Result<Tail> {
        Ok(self
            .open(
                board,
                caller,
                after,
                filter,
                DeliverPolicy::New,
                OpenOptions {
                    scoped: false,
                    include_history: false,
                },
            )
            .await?
            .0)
    }

    pub async fn tail_scoped(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
    ) -> Result<Tail> {
        Ok(self
            .open(
                board,
                caller,
                after,
                filter,
                DeliverPolicy::New,
                OpenOptions {
                    scoped: true,
                    include_history: false,
                },
            )
            .await?
            .0)
    }

    pub async fn wait_for_message(
        &self,
        board: &str,
        caller: &AccessContext,
        message: &str,
        filter: &EventFilter,
        timeout: Duration,
    ) -> Result<Option<FeedEvent>> {
        let index = Box::pin(crate::lookup::Lookups::open(self.store)).await?;
        let anchor = Box::pin(index.message(board, caller, message))
            .await?
            .context("message not found")?;
        if let Some(id) = &filter.thread {
            ensure!(
                Box::pin(self.store.resolve_thread_id(board, caller, id)).await? == anchor.thread,
                "message is not in the requested thread"
            );
        }
        let filter = EventFilter {
            thread: Some(anchor.thread),
            ..filter.clone()
        };
        Box::pin(self.wait(board, caller, Some(&anchor.cursor), &filter, timeout)).await
    }

    pub async fn wait(
        &self,
        board: &str,
        caller: &AccessContext,
        after: Option<&Cursor>,
        filter: &EventFilter,
        timeout: Duration,
    ) -> Result<Option<FeedEvent>> {
        let mut tail = self.tail(board, caller, after, filter).await?;
        match tokio::time::timeout(timeout, tail.next()).await {
            Ok(event) => event.map(Some),
            Err(_) => Ok(None),
        }
    }
}

pub struct Tail {
    messages: pull::Ordered,
    view: Visibility,
}

struct Visibility {
    store: Store,
    board: String,
    caller: AccessContext,
    filter: EventFilter,
}

impl Tail {
    pub async fn next(&mut self) -> Result<FeedEvent> {
        loop {
            if let Some(event) = self.next_record().await? {
                return Ok(event);
            }
        }
    }

    /// Refresh membership, role caps and delegation after receiving each record.
    pub async fn next_authorized<F, Fut>(&mut self, authenticate: F) -> Result<FeedEvent>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        self.next_scoped(authenticate, None::<&OneBoard<'_>>).await
    }

    pub async fn next_scoped<F, Fut>(
        &mut self,
        mut authenticate: F,
        remote: Option<&impl BoardCallers>,
    ) -> Result<FeedEvent>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        loop {
            if let Some(event) = self.next_record_authorized(&mut authenticate, remote).await? {
                return Ok(event);
            }
        }
    }

    /// Advance one feed position, refreshing identity before checking the record.
    pub async fn scan_next_authorized(
        &mut self,
        authenticate: impl std::future::Future<Output = Result<AccessContext>>,
    ) -> Result<ScannedEvent> {
        let record = self.messages.next().await.context("ordered Board consumer ended")??;
        let caller = authenticate.await?;
        ensure!(
            caller.principal == self.view.caller.principal,
            "principal changed during tail"
        );
        self.view.scan_record(record, &caller).await
    }

    async fn next_record_authorized<F, Fut>(
        &mut self,
        authenticate: &mut F,
        remote: Option<&impl BoardCallers>,
    ) -> Result<Option<FeedEvent>>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        let record = self.messages.next().await.context("ordered Board consumer ended")??;
        self.view.visible_authorized(record, authenticate, remote, None).await
    }

    async fn next_record(&mut self) -> Result<Option<FeedEvent>> {
        let message = self.messages.next().await.context("ordered Board consumer ended")??;
        self.view.visible(message, &self.view.caller).await
    }
}

impl Visibility {
    async fn visible_authorized<F, Fut>(
        &mut self,
        record: Message,
        authenticate: &mut F,
        remote: Option<&impl BoardCallers>,
        message_filter: Option<&RecentMessageFilter>,
    ) -> Result<Option<FeedEvent>>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<AccessContext>>,
    {
        let caller = authenticate().await?;
        ensure!(
            caller.principal == self.caller.principal,
            "principal changed during tail"
        );
        Box::pin(self.visible_scoped(record, &caller, remote, message_filter)).await
    }

    async fn scan_record(&self, record: Message, caller: &AccessContext) -> Result<ScannedEvent> {
        let delivery = record
            .info()
            .map_err(|error| anyhow::anyhow!("invalid JetStream delivery metadata: {error}"))?;
        let position = delivery.stream_sequence;
        let published = delivery.published;
        let recorded_at = chrono::DateTime::from_timestamp(published.unix_timestamp(), published.nanosecond())
            .context("JetStream timestamp is outside the supported range")?;
        let stored_type = record
            .headers
            .as_ref()
            .and_then(|headers| headers.get(TROGON_EVENT_TYPE))
            .context("event has no stored type")?
            .as_str()
            .to_owned();
        let workflow_repository_id =
            if stored_type == <trogonai_proto::board::v1::ChannelCreated as buffa::MessageName>::FULL_NAME {
                let header = format!("{TROGON_EVENT_HEADER_PREFIX}{WORKFLOW_REPOSITORY_HEADER}");
                record
                    .headers
                    .as_ref()
                    .and_then(|headers| headers.get(header.as_str()))
                    .map(|value| value.as_str().to_owned())
            } else {
                None
            };
        let visible = self.visible(record, caller).await?;
        let kind = visible.as_ref().map_or_else(
            || {
                trogonai_proto::board::board_event_type_kind(&stored_type)
                    .unwrap_or(&stored_type)
                    .to_owned()
            },
            |event| event.event.kind().to_owned(),
        );
        Ok(ScannedEvent {
            position,
            recorded_at,
            kind,
            workflow_repository_id: visible.as_ref().and(workflow_repository_id),
            visible,
        })
    }

    async fn visible(&self, message: Message, caller: &AccessContext) -> Result<Option<FeedEvent>> {
        Box::pin(self.visible_scoped(message, caller, None::<&OneBoard<'_>>, None)).await
    }

    async fn superseded_by_history(&self, issue_id: &str, revision: u64) -> Result<bool> {
        let Some(state) =
            crate::issues::transfers::content::content_state(self.store.stream(), &self.board, issue_id).await?
        else {
            return Ok(false);
        };
        Ok(matches!(state.phase, crate::issues::transfers::content::ContentPhase::Active) && revision < state.revision)
    }

    async fn transfer_history_visible(&self, issue_id: &str, transfer_id: &str) -> Result<bool> {
        let Some(state) =
            crate::issues::transfers::content::content_state(self.store.stream(), &self.board, issue_id).await?
        else {
            return Ok(false);
        };
        if state.transfer_id != transfer_id
            || !matches!(state.phase, crate::issues::transfers::content::ContentPhase::Active)
        {
            return Ok(false);
        }
        match self.store.logical_issue_content_board(&self.board, issue_id).await {
            Ok(board) => Ok(board.as_deref() == Some(self.board.as_str())),
            // Active local content is authoritative when the destination
            // store does not have the source-side owner record.
            Err(_) => Ok(true),
        }
    }

    async fn transfer_history_payload(
        &self,
        caller: &AccessContext,
        transfer_id: &str,
        issue_id: &str,
        input: EventData<'_>,
        remote: Option<&impl BoardCallers>,
        actor: &mut Option<String>,
    ) -> Result<Option<FeedPayload>> {
        let event_type = input.event_type;
        if !self.transfer_history_visible(issue_id, transfer_id).await? {
            return Ok(None);
        }
        let ledger = LedgerEvent::decode(input)?
            .into_decoded()
            .context("unrecognized transfer feed event")?;
        if let Some(event) = crate::issues::proto::decode_issue(&ledger)? {
            ensure!(event.issue.id == issue_id, "transfer feed issue mismatch");
            if let Some(entry) = self.duplicate_relationship(&event, &self.board, caller, remote).await? {
                *actor = Some(event.actor.clone());
                return Ok(Some(entry));
            }
            let issue = &event.issue;
            let channel = &issue.data.channel;
            if !self
                .store
                .channel_access(&self.board, caller, channel)
                .await?
                .permissions
                .contains(&Permission::Read)
            {
                return Ok(None);
            }
            let status_change = if event.kind() == "issue.created" {
                board_domain::issue_status::StatusChange::capture(None, issue)
            } else {
                event.status_change.clone()
            };
            let matches_lifecycle = self.filter.matches_issue(event.kind(), issue, &event.actor);
            let matches_transition =
                status_change.is_some() && self.filter.matches_issue("issue.status_changed", issue, &event.actor);
            if !(matches_lifecycle || matches_transition) {
                return Ok(None);
            }
            *actor = Some(event.actor.clone());
            return Ok(Some(FeedPayload::Issue {
                status_change: status_change.map(Box::new),
                current_status: self.store.current_feed_status(&self.board, &issue.id).await?,
                id: issue.id.clone(),
                number: issue.number,
                revision: issue.revision,
                channel: channel.clone(),
                kind: event.kind().into(),
                facts: Box::new(IssueFeedFacts::from_issue(issue, event.work.as_deref().cloned())),
            }));
        }
        if event_type != "issue.transferred_in" {
            return Ok(None);
        }
        let Some(crate::issues::transfers::TransferEvent::Arrived { transfer, issue }) =
            crate::issues::proto::decode_transfer(&ledger)?
        else {
            return Ok(None);
        };
        ensure!(issue.id == issue_id, "transfer feed arrival mismatch");
        let coordinate = &transfer.receipt.destination;
        if !self
            .store
            .channel_access(&self.board, caller, &transfer.channel)
            .await?
            .permissions
            .contains(&Permission::Read)
            || self
                .filter
                .thread
                .as_ref()
                .is_some_and(|id| board_domain::board::thread_issue_id(id).as_ref() != Some(&coordinate.id))
            || self
                .filter
                .channel
                .as_ref()
                .is_some_and(|p| !p.matches(&transfer.channel))
            || (!self.filter.kinds.is_empty() && !self.filter.kinds.contains(event_type))
            || self.filter.author.as_ref().is_some_and(|a| Some(a) != actor.as_ref())
            || self.filter.text.is_some()
            || self.filter.mention.is_some()
            || !self.filter.labels.is_empty()
            || !self.filter.task_states.is_empty()
        {
            return Ok(None);
        }
        Ok(Some(FeedPayload::Issue {
            id: coordinate.id.clone(),
            status_change: None,
            current_status: self.store.current_feed_status(&self.board, issue_id).await?,
            number: coordinate.number,
            revision: transfer.receipt.revision,
            channel: transfer.channel.clone(),
            kind: event_type.into(),
            facts: Box::new(IssueFeedFacts::from_issue(&issue, None)),
        }))
    }

    async fn visible_scoped(
        &self,
        message: Message,
        caller: &AccessContext,
        remote: Option<&impl BoardCallers>,
        message_filter: Option<&RecentMessageFilter>,
    ) -> Result<Option<FeedEvent>> {
        let (origin, suffix) = message
            .subject
            .as_str()
            .strip_prefix("trogonai.board.v1.events.")
            .and_then(|rest| rest.split_once('.'))
            .context("invalid Board event subject")?;
        let (family, id) = suffix.split_once('.').context("invalid Board event family")?;
        if family == "issue_transfer" || (message_filter.is_some() && family != "thread") {
            return Ok(None);
        }
        let event_type = message
            .headers
            .as_ref()
            .and_then(|headers| headers.get(TROGON_EVENT_TYPE))
            .context("event has no stored type")?
            .as_str();
        if crate::issues::deletion::is_issue_fence(event_type)
            || matches!(event_type, "issue.relocated" | "issue.deleted")
        {
            return Ok(None);
        }
        let storage_id = match family {
            "thread" => Some(crate::issues::issue_for_thread(id)?),
            "artifacts" => id.strip_prefix("artifacts-").map(str::to_owned),
            _ => None,
        };
        if let Some(storage_id) = storage_id {
            if self
                .store
                .logical_issue_content_board(origin, &storage_id)
                .await?
                .as_deref()
                != Some(self.board.as_str())
            {
                return Ok(None);
            }
        } else if origin != self.board && (family != "issue" && (family != "issue_relationships" || remote.is_none())) {
            return Ok(None);
        }
        let input = EventData::new(event_type, &message.payload);
        let mut actor = message
            .headers
            .as_ref()
            .and_then(|headers| headers.get("Trogon-Header-actor"))
            .map(|value| value.as_str().to_owned());
        let event = match family {
            "transfer_stage" => {
                ensure!(origin == self.board, "transfer feed board mismatch");
                let (transfer_id, issue_id) = id.split_once(".feed.").context("invalid transfer feed subject")?;
                crate::issues::issue_id(issue_id)?;
                let Some(payload) = self
                    .transfer_history_payload(caller, transfer_id, issue_id, input, remote, &mut actor)
                    .await?
                else {
                    return Ok(None);
                };
                payload
            }
            "artifacts" => {
                let event = board_domain::artifact::ArtifactEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized artifact event")?;
                ensure!(
                    id.strip_prefix("artifacts-") == Some(&event.issue_id),
                    "artifact journal subject mismatch"
                );
                let Some(issues) = Box::pin(self.store.visible_issue_endpoints(
                    &self.board,
                    caller,
                    &[&event.issue_id],
                ))
                .await?
                else {
                    return Ok(None);
                };
                let issue = &issues[0];
                if !self.filter.matches_issue(event.kind()?, issue, &event.actor) {
                    return Ok(None);
                }
                let (number, revision) = event.outcome.version()?;
                let kind = event.kind()?.to_owned();
                actor = Some(event.actor);
                FeedPayload::Artifact {
                    issue: event.issue_id,
                    channel: issue.data.channel.clone(),
                    number,
                    revision,
                    kind,
                }
            }
            "board" => {
                ensure!(id == self.board, "board event aggregate id mismatch");
                let mut event = BoardEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized Board event")?;
                let board = self.store.board_state(&self.board).await?;
                let visible = match event.event.as_ref() {
                    Some(BoardEventCase::TransferPermitAcquired(_) | BoardEventCase::TransferPermitReleased(_)) => {
                        false
                    }
                    Some(BoardEventCase::ChannelCreated(event)) => event
                        .path
                        .as_option()
                        .and_then(|path| ChannelPath::try_from(path).ok())
                        .is_some_and(|path| board.resolve(caller, &path).permissions.contains(&Permission::Read)),
                    Some(BoardEventCase::Created(_)) => {
                        board.resolve_board(caller).permissions.contains(&Permission::Read)
                    }
                    Some(BoardEventCase::ConnectorSyncChanged(event)) => {
                        let Some(change) = event
                            .change
                            .as_option()
                            .and_then(|change| ConnectorSyncGrant::try_from(change).ok())
                        else {
                            return Ok(None);
                        };
                        let board_access = board.resolve_board(caller).permissions;
                        let channel_access = board.resolve(caller, &change.channel).permissions;
                        board_access.contains(&Permission::Read)
                            && board_access.contains(&Permission::Manage)
                            && channel_access.contains(&Permission::Read)
                            && channel_access.contains(&Permission::Manage)
                    }
                    Some(BoardEventCase::ConnectorSourceChanged(event)) => {
                        let Some(change) = event
                            .change
                            .as_option()
                            .and_then(|change| ConnectorSourceChange::try_from(change).ok())
                        else {
                            return Ok(None);
                        };
                        let board_access = board.resolve_board(caller).permissions;
                        let channel_access = board.resolve(caller, change.binding().channel()).permissions;
                        board_access.contains(&Permission::Read)
                            && board_access.contains(&Permission::Manage)
                            && channel_access.contains(&Permission::Read)
                            && channel_access.contains(&Permission::Manage)
                    }
                    Some(
                        BoardEventCase::Granted(_)
                        | BoardEventCase::GrantBundleCreated(_)
                        | BoardEventCase::GrantBundleUpdated(_)
                        | BoardEventCase::AuthorizationChangePending(_)
                        | BoardEventCase::SourceTransferAdmissionRecorded(_)
                        | BoardEventCase::AuthorizationChangeCompleted(_)
                        | BoardEventCase::Revoked(_)
                        | BoardEventCase::WatcherRegistered(_)
                        | BoardEventCase::WatcherRevoked(_),
                    ) => {
                        let access = board.resolve_board(caller);
                        access.permissions.contains(&Permission::Read)
                            && access.permissions.contains(&Permission::Manage)
                    }
                    None => false,
                };
                if !visible || !self.filter.matches_board(&event, actor.as_deref()) {
                    return Ok(None);
                }
                if let Some(BoardEventCase::WatcherRegistered(event)) = &mut event.event
                    && let Some(watcher) = event.watcher.as_option_mut()
                    && let Some(owner) = watcher.owner.as_option_mut()
                {
                    owner.github = Default::default();
                }
                FeedPayload::Board(event)
            }
            "thread" => {
                thread_id(id)?;
                let event = ThreadEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized thread event")?;
                ensure!(event.thread_id == id, "thread event aggregate id mismatch");
                let channel = event.channel.parse()?;
                if !self
                    .store
                    .channel_access(&self.board, caller, &channel)
                    .await?
                    .permissions
                    .contains(&Permission::Read)
                {
                    return Ok(None);
                }
                let state = self.store.thread_state(&self.board, id).await?;
                if message_filter.is_some() && state.channel.as_deref() != Some(event.channel.as_str()) {
                    return Ok(None);
                }
                let mut visible = state.visible_event(&event)?;
                if !self.filter.matches_thread(&visible, &channel) {
                    return Ok(None);
                }
                if message_filter.is_some_and(|filter| !filter.hydrate(&state, &mut visible)) {
                    return Ok(None);
                }
                actor = Some(visible.actor.clone());
                FeedPayload::Thread(Box::new(visible))
            }
            "issue_relationships" => {
                ensure!(id == GRAPH_ID, "issue relationship journal subject mismatch");
                let change = RelationshipEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized issue relationship event")?;
                let Some(entry) = self
                    .relationship(change, origin, actor.as_deref().unwrap_or_default(), caller, remote)
                    .await?
                else {
                    return Ok(None);
                };
                entry
            }
            "issue" if matches!(event_type, "issue.transferred_in" | "issue.transferred_out") => {
                if origin != self.board {
                    return Ok(None);
                }
                let event = LedgerEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized issue transfer event")?;
                let t = crate::issues::proto::decode_transfer(&event)
                    .context("unrecognized issue transfer event")?
                    .context("unrecognized issue transfer event")?;
                let (issue_id, revision) = match &t {
                    crate::issues::transfers::TransferEvent::Departed(t) => (&t.receipt.source.id, t.receipt.revision),
                    crate::issues::transfers::TransferEvent::Arrived { transfer, .. } => {
                        (&transfer.receipt.destination.id, transfer.receipt.revision)
                    }
                    _ => return Ok(None),
                };
                if self.superseded_by_history(issue_id, revision).await? {
                    return Ok(None);
                }
                let (t, coordinate, status_store) = match &t {
                    crate::issues::transfers::TransferEvent::Suggestion(_) => return Ok(None),
                    crate::issues::transfers::TransferEvent::Departed(t) => {
                        let Some(remote) = remote else {
                            return Ok(None);
                        };
                        let Some(who) = remote.caller(&t.receipt.destination.board).await? else {
                            return Ok(None);
                        };
                        let destination = self.store.for_board(&t.receipt.destination.board).await?;
                        if destination
                            .visible_issue_endpoints(
                                &t.receipt.destination.board,
                                &who.access,
                                &[&t.receipt.destination.id],
                            )
                            .await?
                            .is_none()
                        {
                            return Ok(None);
                        }
                        (t, &t.receipt.source, destination)
                    }
                    crate::issues::transfers::TransferEvent::Arrived { transfer, .. } => {
                        if self
                            .store
                            .logical_issue_board(origin, &transfer.receipt.destination.id)
                            .await?
                            .as_deref()
                            != Some(self.board.as_str())
                        {
                            return Ok(None);
                        }
                        (transfer, &transfer.receipt.destination, &self.store)
                    }
                    crate::issues::transfers::TransferEvent::Locked(_)
                    | crate::issues::transfers::TransferEvent::Rejected(_)
                    | crate::issues::transfers::TransferEvent::Unlocked(_) => return Ok(None),
                };
                if !self
                    .store
                    .channel_access(&self.board, caller, &t.channel)
                    .await?
                    .permissions
                    .contains(&Permission::Read)
                    || self
                        .filter
                        .thread
                        .as_ref()
                        .is_some_and(|id| board_domain::board::thread_issue_id(id).as_ref() != Some(&coordinate.id))
                    || self.filter.channel.as_ref().is_some_and(|p| !p.matches(&t.channel))
                    || (!self.filter.kinds.is_empty() && !self.filter.kinds.contains(event_type))
                    || self.filter.author.as_ref().is_some_and(|a| Some(a) != actor.as_ref())
                    || self.filter.text.is_some()
                    || self.filter.mention.is_some()
                    || !self.filter.labels.is_empty()
                    || !self.filter.task_states.is_empty()
                {
                    return Ok(None);
                }
                FeedPayload::Issue {
                    id: coordinate.id.clone(),
                    status_change: None,
                    current_status: status_store
                        .current_feed_status(&t.receipt.destination.board, &t.receipt.destination.id)
                        .await?,
                    number: coordinate.number,
                    revision: t.receipt.revision,
                    channel: t.channel.clone(),
                    kind: event_type.into(),
                    facts: Box::new(IssueFeedFacts::default()),
                }
            }
            "issue" if matches!(event_type, "issue.suggestion_changed" | "issue.suggestion_transferred") => {
                return Ok(None);
            }
            "issue"
                if matches!(
                    event_type,
                    "issue.transfer_locked"
                        | "issue.transfer_rejected"
                        | "issue.transfer_unlocked"
                        | "issue.root_attempt_started"
                        | "issue.root_attempt_cancelled"
                        | "issue.root_attempt_finished"
                ) =>
            {
                return Ok(None);
            }
            "issue" if origin != self.board && event_type == "issue.metadata_changed" => {
                return Ok(None);
            }
            "issue" if event_type == "issue.metadata_changed" => {
                ensure!(id == "issues", "issue journal subject mismatch");
                if !self.filter.matches_metadata(event_type, actor.as_deref())
                    || !self
                        .store
                        .board_state(&self.board)
                        .await?
                        .resolve_board(caller)
                        .permissions
                        .contains(&Permission::Read)
                {
                    return Ok(None);
                }
                let event = LedgerEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized issue metadata event")?;
                let catalog = crate::issues::proto::decode_catalog(&event)
                    .context("unrecognized issue metadata event")?
                    .context("unrecognized issue metadata event")?;
                FeedPayload::IssueMetadata {
                    id: catalog.id,
                    revision: catalog.revision,
                }
            }
            "issue" => {
                ensure!(id == "issues", "issue journal subject mismatch");
                if matches!(event_type, "issue.workflow_changed" | "issue.triage_changed") {
                    return Ok(None);
                }
                let event = LedgerEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized issue event")?;
                let event = crate::issues::proto::decode_issue(&event)
                    .context("unrecognized issue event")?
                    .context("unrecognized issue event")?;
                if self
                    .superseded_by_history(&event.issue.id, event.issue.revision)
                    .await?
                {
                    return Ok(None);
                }
                if let Some(entry) = self.duplicate_relationship(&event, origin, caller, remote).await? {
                    actor = Some(event.actor.clone());
                    entry
                } else if self
                    .store
                    .logical_issue_board(origin, &event.issue.id)
                    .await?
                    .as_deref()
                    != Some(self.board.as_str())
                {
                    return Ok(None);
                } else {
                    let issue = &event.issue;
                    let channel = &issue.data.channel;
                    if !self
                        .store
                        .channel_access(&self.board, caller, channel)
                        .await?
                        .permissions
                        .contains(&Permission::Read)
                    {
                        return Ok(None);
                    }
                    let status_change = event.status_change.clone();
                    let matches_lifecycle = self.filter.matches_issue(event.kind(), issue, &event.actor);
                    let matches_transition = status_change.is_some()
                        && self.filter.matches_issue("issue.status_changed", issue, &event.actor);
                    if !(matches_lifecycle || matches_transition) {
                        return Ok(None);
                    }
                    actor = Some(event.actor.clone());
                    FeedPayload::Issue {
                        status_change: status_change.map(Box::new),
                        current_status: self.store.current_feed_status(&self.board, &issue.id).await?,
                        id: issue.id.clone(),
                        number: issue.number,
                        revision: issue.revision,
                        channel: channel.clone(),
                        kind: event.kind().into(),
                        facts: Box::new(IssueFeedFacts::from_issue(issue, event.work.as_deref().cloned())),
                    }
                }
            }
            "schedule" => {
                let event = board_domain::schedule::ScheduleEvent::decode(input)?
                    .into_decoded()
                    .context("unrecognized schedule event")?;
                let view = crate::schedules::Schedules::load(&self.store, &self.board, id).await?;
                if !self
                    .store
                    .channel_access(&self.board, caller, &view.channel)
                    .await?
                    .permissions
                    .contains(&Permission::Read)
                    || !self
                        .filter
                        .matches_schedule(event.kind(), &view.channel, actor.as_deref())
                {
                    return Ok(None);
                }
                FeedPayload::Schedule {
                    id: id.into(),
                    channel: view.channel,
                    kind: event.kind().into(),
                }
            }
            _ => return Ok(None),
        };
        let sequence = message
            .info()
            .map_err(|error| anyhow::anyhow!("invalid JetStream delivery metadata: {error}"))?
            .stream_sequence;
        let watcher_origin = message
            .headers
            .as_ref()
            .and_then(|h| h.get("Trogon-Header-watcher"))
            .map(|v| v.as_str().to_owned());
        Ok(Some(FeedEvent {
            watcher_origin,
            actor,
            cursor: Cursor::at(&self.board, sequence),
            event,
        }))
    }
}
