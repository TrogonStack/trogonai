// Deep futures overflow 2 MiB tokio worker stacks in debug builds (#2541): box them.
#![cfg_attr(not(test), deny(clippy::large_futures))]
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Board persistence on a JetStream connection scoped to one tenant account.
//! Callers authenticate and authorize principals before executing commands.

pub mod access;
mod aggregate;
mod attachment_claims;
pub mod attachment_imports;
mod authorization;
mod caller;
mod clock;
mod constants;
mod cursor;
mod dependency_action;
mod family_guard;
#[cfg(test)]
mod fixture_events;
mod on_empty;
mod relationship_graph;
mod relationship_scope;
mod reservation;
mod schedule_occurrence;
mod subject_journal;
pub use issues::artifacts;
pub mod attachments;
pub mod board_schemas;
mod board_stores;
pub mod collaboration;
pub mod connector_admission;
mod connector_authorization;
pub mod connector_change;
mod connector_claims;
pub mod connector_delivery;
mod connector_identity;
pub mod connector_import;
mod connector_import_journal;
mod connector_intake;
mod connector_lookup;
mod connector_write;
pub mod feed;
mod fences;
pub mod gateway_ingress;
pub mod github_automation;
pub mod handles;
pub mod inbox;
pub mod insights;
pub mod issue_relationships;
pub mod issues;
mod keyed_streams;
pub mod lookup;
mod lookup_index;
pub mod projects;
pub mod pull_watchers;
mod reactors;
mod requests;
pub mod schedules;
pub mod schema;
mod snapshot;
mod state_cache;
pub mod tasks;
pub mod tenant_definitions;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod thread_history;
mod thread_revision;
pub mod views;
pub mod watchers;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{self, kv};
use board_domain::board::{Board, BoardCommand, BoardEvent};
use board_domain::task::TaskCommand;
use board_domain::thread::{ThreadAction, ThreadCommand, ThreadEvent, ThreadState};
use futures_util::StreamExt;
use trogon_decider::{Evolve, StateSnapshot};
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, ensure_bucket,
    ensure_stream, subject_current_position,
};
use trogon_decider_runtime::{
    ConflictRetryLimit, EventDecode, EventDecodeOutcome, ExecutionResult, ReadFrom, ReadStreamRequest,
    SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType, StreamRead,
};

fn valid_id(value: &str, prefix: &str) -> bool {
    let Some(id) = value.strip_prefix(prefix) else {
        return false;
    };
    id.len() == 26
        && matches!(id.as_bytes()[0], b'0'..=b'7')
        && id.bytes().all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InvalidRequestError(pub &'static str);
pub use InvalidRequestError as InvalidRequest;

#[derive(Debug, thiserror::Error)]
#[error("supervision writes require a Board deployment with compatible readers")]
pub struct SupervisionWritesDisabledError;

pub fn board_id(value: &str) -> Result<()> {
    ensure!(valid_id(value, "brd-"), InvalidRequest(constants::INVALID_BOARD_ID));
    Ok(())
}

pub(crate) fn thread_id(value: &str) -> Result<()> {
    ensure!(valid_id(value, "thr-"), InvalidRequest(constants::INVALID_THREAD_ID));
    Ok(())
}

#[derive(Clone, Copy)]
enum Family {
    Artifacts,
    Board,
    Thread,
    Schedule,
    Issues,
    Reservation,
    IssueForm,
    IssueHome,
    IssueOwner,
    IssueTransfer,
    TransferThread,
    TransferArtifacts,
    TransferContent,
    TaskBatch,
    TaskClaim,
    TaskGraph,
    TaskPlan,
    TaskReactor,
}

#[derive(Clone)]
struct Resolver {
    deletions: std::sync::Arc<issues::deletion::DeletionProjection>,
    scope: SubjectScope,
    board: String,
    family: Family,
}

#[derive(Debug, thiserror::Error)]
enum ResolveError {
    #[error("invalid aggregate id")]
    InvalidId,
    #[error("issue unavailable")]
    Displaced,
    #[error("issue unavailable")]
    Deleted,
    #[error(transparent)]
    Route(#[from] anyhow::Error),
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl ResolveError {
    fn is_deleted(error: &anyhow::Error) -> bool {
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<Self>(), Some(Self::Deleted)))
    }
}

impl StreamSubjectResolver<str> for Resolver {
    type Error = ResolveError;
    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }
    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        id: &str,
    ) -> Result<SubjectState, ResolveError> {
        let valid = match self.family {
            Family::Artifacts | Family::TransferArtifacts => {
                id.strip_prefix("artifacts-").is_some_and(|id| valid_id(id, "thr-"))
            }
            Family::Board => id == self.board,
            Family::TransferContent
            | Family::Thread
            | Family::TransferThread
            | Family::IssueHome
            | Family::IssueOwner => valid_id(id, "thr-"),
            Family::TaskBatch => id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            Family::Schedule => valid_id(id, "sch-"),
            Family::Issues => id == "issues",
            Family::TaskClaim | Family::TaskPlan => {
                id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }
            Family::Reservation => valid_id(id, "res-"),
            Family::IssueTransfer => board_domain::issue_book::TransferId::parse(id).is_ok(),
            Family::IssueForm => board_domain::issue_form::valid_id(id),
            Family::TaskReactor => id == "reactor",
            Family::TaskGraph => id == "graph",
        };
        if !valid {
            return Err(ResolveError::InvalidId);
        }
        let physical = match self.family {
            Family::Thread => Some((id, "thread")),
            Family::Artifacts => id.strip_prefix("artifacts-").map(|thread| (thread, "artifacts")),
            _ => None,
        };
        let subject = if let Some((_, family)) = physical {
            StreamSubject::new(format!("trogonai.board.v1.events.{}.{family}.{id}", self.board))?
        } else {
            StreamSubject::new(format!("{}{id}", self.scope.as_prefix()))?
        };
        // An in-flight writer must carry its pre-fence position through the availability check.
        let current_position = subject_current_position(stream, &subject).await?;
        if let Some((thread, _)) = physical {
            let content = issues::transfers::content::content_state(stream, &self.board, thread).await?;
            if let Some(state) = &content
                && matches!(
                    state.phase,
                    issues::transfers::content::ContentPhase::Staging
                        | issues::transfers::content::ContentPhase::Prepared
                        | issues::transfers::content::ContentPhase::Activating
                        | issues::transfers::content::ContentPhase::Inactive
                )
            {
                return Err(ResolveError::Displaced);
            }
            let active = content
                .as_ref()
                .is_some_and(|state| state.phase == issues::transfers::content::ContentPhase::Active);
            let home = match issues::transfers::binding(stream, &self.board, thread).await {
                Ok(Some(t)) => {
                    if t.receipt.destination.board != self.board {
                        return Err(ResolveError::Displaced);
                    }
                    t.home
                }
                Ok(None) => self.board.clone(),
                Err(_) if active => self.board.clone(),
                Err(error) => return Err(error.into()),
            };
            if Box::pin(self.deletions.deleted(&home, thread)).await?
                || (home != self.board && Box::pin(self.deletions.deleted(&self.board, thread)).await?)
            {
                return Err(ResolveError::Deleted);
            }
        }
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// A tenant's handle on the Board streams and buckets. Cloning is cheap: the NATS handles, which
/// add up to over 20 KB, sit behind one shared [`StoreHandles`], so a `Store` held across an
/// await does not bloat the future or poll frame that holds it.
#[derive(Clone)]
pub struct Store {
    tenant_id: String,
    supervision_writes: bool,
    live_run_details: bool,
    #[cfg(feature = "test-support")]
    skip_link_reconcile: bool,
    #[cfg(feature = "test-support")]
    fail_deletion_catch_up: bool,
    #[cfg(feature = "test-support")]
    fail_permission_reads: bool,
    #[cfg(feature = "test-support")]
    fail_inbox_source: bool,
    #[cfg(feature = "test-support")]
    fail_inbox_subscription: bool,
    #[cfg(feature = "test-support")]
    inbox_sync_pause: Option<std::sync::Arc<InboxSyncPause>>,
    board_stores: Option<std::sync::Arc<board_stores::BoardStores>>,
    shared: std::sync::Arc<StoreHandles>,
}

#[cfg(feature = "test-support")]
pub struct InboxSyncPause {
    arrived: tokio::sync::Notify,
    release: tokio::sync::Notify,
    armed: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "test-support")]
impl InboxSyncPause {
    pub fn new() -> Self {
        Self {
            arrived: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            armed: std::sync::atomic::AtomicBool::new(true),
        }
    }

    pub async fn arrived(&self) {
        self.arrived.notified().await;
    }

    pub fn release(&self) {
        self.release.notify_one();
    }

    async fn wait(&self) {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.arrived.notify_one();
            self.release.notified().await;
        }
    }
}

#[cfg(feature = "test-support")]
impl Default for InboxSyncPause {
    fn default() -> Self {
        Self::new()
    }
}

/// The NATS streams, buckets and projections every clone of a [`Store`] shares. Only
/// [`Store::open`] builds one; its lazily opened buckets are opened once for every clone.
pub struct StoreHandles {
    deletions: std::sync::Arc<issues::deletion::DeletionProjection>,
    gateway_replayers: gateway_ingress::GatewayReplayers,
    lookup_buckets: tokio::sync::OnceCell<lookup::LookupBuckets>,
    attachment_blobs: tokio::sync::OnceCell<jetstream::object_store::ObjectStore>,
    attachment_refs: tokio::sync::OnceCell<kv::Store>,
    pull_watchers: tokio::sync::OnceCell<pull_watchers::PullWatchers>,
    pub handles: handles::Handles,
    js: jetstream::Context,
    stream: jetstream::stream::Stream,
    snapshots: kv::Store,
    access_cache: kv::Store,
    requests: keyed_streams::KeyedStreams,
    views: keyed_streams::KeyedStreams,
    uploads: keyed_streams::KeyedStreams,
    github_automation: keyed_streams::KeyedStreams,
    projects: keyed_streams::KeyedStreams,
    subscriptions: keyed_streams::KeyedStreams,
    inbox: keyed_streams::KeyedStreams,
    pub schemas: schema::Schemas,
    pub board_schemas: board_schemas::BoardSchemas,
}

impl std::ops::Deref for Store {
    type Target = StoreHandles;

    fn deref(&self) -> &StoreHandles {
        &self.shared
    }
}

impl Store {
    pub async fn open(js: jetstream::Context) -> Result<Self> {
        let stream = ensure_stream(
            &js,
            jetstream::stream::Config {
                name: "BOARD_EVENTS".into(),
                subjects: vec!["trogonai.board.v1.events.>".into()],
                allow_atomic_publish: true,
                ..Default::default()
            },
        )
        .await?;
        let snapshots = ensure_bucket(
            &js,
            kv::Config {
                bucket: "board-snapshots".into(),
                history: 1,
                ..Default::default()
            },
        )
        .await?;
        let schemas = schema::Schemas::open(js.clone()).await?;
        let access_cache = ensure_bucket(
            &js,
            kv::Config {
                bucket: "board-access".into(),
                history: 1,
                max_age: std::time::Duration::from_secs(300),
                ..Default::default()
            },
        )
        .await?;
        let shared = StoreHandles {
            deletions: std::sync::Arc::new(issues::deletion::DeletionProjection::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
            )?),
            gateway_replayers: Default::default(),
            lookup_buckets: Default::default(),
            attachment_blobs: Default::default(),
            attachment_refs: Default::default(),
            pull_watchers: Default::default(),
            access_cache,
            requests: keyed_streams::KeyedStreams::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
                constants::REQUESTS_SCOPE,
            ),
            subscriptions: keyed_streams::KeyedStreams::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
                constants::SUBSCRIPTIONS_SCOPE,
            ),
            inbox: keyed_streams::KeyedStreams::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
                constants::INBOX_SCOPE,
            ),
            views: keyed_streams::KeyedStreams::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
                constants::VIEWS_SCOPE,
            ),
            uploads: keyed_streams::KeyedStreams::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
                constants::UPLOADS_SCOPE,
            ),
            github_automation: keyed_streams::KeyedStreams::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
                constants::GITHUB_AUTOMATION_SCOPE,
            ),
            projects: keyed_streams::KeyedStreams::new(
                js.clone(),
                stream.clone(),
                snapshots.clone(),
                constants::PROJECTS_SCOPE,
            ),
            handles: handles::Handles::new(js.clone(), stream.clone(), snapshots.clone()),
            schemas,
            board_schemas: board_schemas::BoardSchemas::new(js.clone()),
            js,
            stream,
            snapshots,
        };
        Ok(Self {
            tenant_id: "default".to_owned(),
            supervision_writes: false,
            live_run_details: false,
            #[cfg(feature = "test-support")]
            skip_link_reconcile: false,
            #[cfg(feature = "test-support")]
            fail_deletion_catch_up: false,
            #[cfg(feature = "test-support")]
            fail_permission_reads: false,
            #[cfg(feature = "test-support")]
            fail_inbox_source: false,
            #[cfg(feature = "test-support")]
            fail_inbox_subscription: false,
            #[cfg(feature = "test-support")]
            inbox_sync_pause: None,
            board_stores: None,
            shared: std::sync::Arc::new(shared),
        })
    }

    /// Sets the tenant account id used to derive Files import ids. The
    /// deployment supplies the same account id to the Files service.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = tenant_id.into();
        self
    }

    /// Enable only after every reader of the shared event stream understands supervision events.
    pub fn with_supervision_writes(mut self, enabled: bool) -> Self {
        self.supervision_writes = enabled;
        self
    }

    /// Detailed run references remain in the event stream after a claim ends.
    pub fn with_live_run_details(mut self, enabled: bool) -> Self {
        self.live_run_details = enabled;
        self
    }

    pub fn tenant_id(&self) -> &str {
        &self.tenant_id
    }

    pub(crate) fn stream(&self) -> &jetstream::stream::Stream {
        &self.stream
    }

    fn aggregate(&self, board: &str, family: Family) -> Result<aggregate::Aggregate> {
        board_id(board)?;
        let kind = match family {
            Family::Artifacts | Family::TransferArtifacts => "artifacts",
            Family::TransferContent => "transfer_content",
            Family::Board => "board",
            Family::Thread | Family::TransferThread => "thread",
            Family::TaskBatch => "task_batch",
            Family::Schedule => "schedule",
            Family::Issues => "issue",
            Family::Reservation => "reservation",
            Family::IssueForm => "issue_form",
            Family::IssueTransfer => "issue_transfer",
            Family::IssueHome => "issue_home",
            Family::IssueOwner => "issue_owner",
            Family::TaskClaim => "task_claim",
            Family::TaskGraph => "task_graph",
            Family::TaskPlan => "task_plan",
            Family::TaskReactor => "task_reactor",
        };
        let scope = if matches!(family, Family::Artifacts | Family::Thread) {
            SubjectScope::new("trogonai.board.v1.events")?
        } else {
            SubjectScope::new(format!("trogonai.board.v1.events.{board}.{kind}"))?
        };
        Ok(aggregate::Aggregate(
            JetStreamStore::builder(self.js.clone(), self.stream.clone(), self.snapshots.clone())
                .with_subject_resolver(Resolver {
                    deletions: self.deletions.clone(),
                    scope,
                    board: board.to_owned(),
                    family,
                }),
        ))
    }

    /// Form IDs share no prefix with other aggregate IDs, so their snapshots get a separate key space.
    fn family_snapshot(&self, board: &str, family: Family) -> snapshot::AggregateSnapshot {
        match family {
            Family::TaskReactor => self.snapshot(&format!("{board}.task_reactor")),
            Family::TaskGraph => self.snapshot(&format!("{board}.task_graph")),
            Family::TaskPlan => self.snapshot(&format!("{board}.task_plan")),
            Family::IssueForm => self.snapshot(&format!("{board}.issue_form")),
            _ => self.snapshot(board),
        }
    }

    pub async fn board(&self, cmd: &BoardCommand) -> Result<ExecutionResult<Board, BoardEvent>> {
        let adapter = self.aggregate(&cmd.board_id, Family::Board)?;
        let snapshots = self.snapshot(&cmd.board_id);
        let execution = snapshots.command(&adapter, cmd);
        Ok(Box::pin(execution.execute()).await?)
    }

    pub async fn thread(&self, board: &str, cmd: &ThreadCommand) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        thread_id(&cmd.thread_id)?;
        ensure!(
            !matches!(
                cmd.action,
                board_domain::thread::ThreadAction::ImportSlackRoot { .. }
                    | board_domain::thread::ThreadAction::ImportSlackReply { .. }
                    | board_domain::thread::ThreadAction::ImportConnectorRoot { .. }
                    | board_domain::thread::ThreadAction::ImportConnectorReply { .. }
                    | board_domain::thread::ThreadAction::ImportConnectorChange { .. }
                    | board_domain::thread::ThreadAction::ConnectorLinks { .. }
                    | board_domain::thread::ThreadAction::CloseGraphEffect { .. }
                    | board_domain::thread::ThreadAction::CloseClaimAttempt { .. }
                    | board_domain::thread::ThreadAction::RecordConnectorDelivery { .. }
                    | board_domain::thread::ThreadAction::LinkAttachmentFile { .. }
                    | board_domain::thread::ThreadAction::MarkAttachmentUnavailable { .. }
            ),
            access::AccessError::Denied
        );
        ensure!(
            !crate::attachment_imports::action_has_provider_attachment(&cmd.action),
            access::AccessError::Denied
        );
        self.schemas.check_action(&cmd.action).await?;
        if requests::reply_id(&cmd.action).is_some() {
            return Box::pin(lookup::Lookups::reply(self, board, cmd)).await;
        }
        if tasks::changes_dependencies(&cmd.action) {
            return Box::pin(tasks::TaskQueue::open(self).await?.graph_command(board, cmd)).await;
        }
        self.append_thread(board, cmd, None).await
    }

    pub(crate) async fn append_thread(
        &self,
        board: &str,
        cmd: &ThreadCommand,
        expected: Option<trogon_decider_runtime::StreamPosition>,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        Box::pin(self.append_thread_recorded(board, cmd, expected, None)).await
    }

    /// Appends a Thread command, stamping the acting principal on each event when the projections
    /// attribute the event to it (connector locations match their claimant by this header).
    pub(crate) async fn append_thread_recorded(
        &self,
        board: &str,
        cmd: &ThreadCommand,
        expected: Option<trogon_decider_runtime::StreamPosition>,
        recorded_actor: Option<&str>,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        self.append_thread_recorded_with_ids(
            board,
            cmd,
            expected,
            recorded_actor,
            connector_write::ConnectorWriteIds::default(),
        )
        .await
    }

    pub(crate) async fn append_thread_recorded_with_ids(
        &self,
        board: &str,
        cmd: &ThreadCommand,
        expected: Option<trogon_decider_runtime::StreamPosition>,
        recorded_actor: Option<&str>,
        ids: connector_write::ConnectorWriteIds,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        if matches!(
            &cmd.action,
            board_domain::thread::ThreadAction::Post { .. }
                | board_domain::thread::ThreadAction::PostWithSync { .. }
                | board_domain::thread::ThreadAction::ImportSlackRoot { .. }
                | board_domain::thread::ThreadAction::ImportConnectorRoot { .. }
                | board_domain::thread::ThreadAction::CreateTask { .. }
                | board_domain::thread::ThreadAction::StartVercelTask { root: Some(_), .. }
        ) {
            let state = self.thread_state(board, &cmd.thread_id).await?;
            if state.decide(cmd).is_ok() {
                Box::pin(self.reserve_native_root(board, &cmd.thread_id, cmd.fingerprint()?)).await?;
            }
        }
        self.execute_thread_command(board, cmd, expected, recorded_actor, ids)
            .await
    }

    async fn execute_thread_command(
        &self,
        board: &str,
        cmd: &ThreadCommand,
        expected: Option<trogon_decider_runtime::StreamPosition>,
        recorded_actor: Option<&str>,
        ids: connector_write::ConnectorWriteIds,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        if !self.supervision_writes
            && matches!(
                &cmd.action,
                ThreadAction::Task {
                    command: TaskCommand::RequestPermission { .. }
                        | TaskCommand::AnswerPermission { .. }
                        | TaskCommand::ClearPermission { .. }
                        | TaskCommand::RecordLiveRun { .. }
                        | TaskCommand::ClearLiveRun { .. },
                    ..
                }
            )
        {
            return Err(SupervisionWritesDisabledError.into());
        }
        let mut filtered;
        let cmd = if !self.live_run_details
            && matches!(
                &cmd.action,
                ThreadAction::Task {
                    command: TaskCommand::RecordLiveRun { .. },
                    ..
                }
            ) {
            filtered = Box::new(cmd.clone());
            if let ThreadAction::Task {
                command: TaskCommand::RecordLiveRun { live_run, .. },
                ..
            } = &mut filtered.action
            {
                *live_run = board_domain::task::v1::TaskLiveRun {
                    agent: live_run.agent.take(),
                    liveness: live_run.liveness.take(),
                    ..Default::default()
                };
            }
            filtered.as_ref()
        } else {
            cmd
        };
        let adapter = self.aggregate(board, Family::Thread)?;
        let snapshots = self.snapshot(board);
        let mut execution = snapshots.command(&adapter, cmd).with_expected_revision(expected);
        // Live reports, renewal, cancellation and decisions can race on the same
        // thread. Re-decide against the winner so the lease and call fences
        // still apply. Never relax an explicit revision supplied by a caller.
        if expected.is_none()
            && let ThreadAction::Task { command, .. } = &cmd.action
            && (command.lease_epoch().is_some()
                || matches!(command, TaskCommand::AnswerPermission { .. } | TaskCommand::Cancel))
        {
            execution = execution.with_conflict_retry(ConflictRetryLimit::try_new(3)?);
        }
        if let Some(command_id) = ids.command_id {
            execution = execution.with_command_id(command_id);
        }
        let mut headers = vec![("board", board)];
        if let Some(actor) = recorded_actor {
            headers.push(("actor", actor));
        }
        if let Some((watcher, _)) = cmd
            .idempotency_key
            .as_deref()
            .and_then(|key| key.strip_prefix("board.watcher."))
            .and_then(|rest| rest.split_once('.'))
        {
            headers.push(("watcher", watcher));
        }
        let occurrence = Box::pin(schedules::occurrence_header(
            self,
            board,
            cmd.idempotency_key.as_deref(),
        ))
        .await?;
        if let Some(occurrence) = occurrence.as_deref() {
            headers.push(("schedule", occurrence));
        }
        execution = execution.with_headers(trogon_decider_runtime::Headers::from_entries(headers)?);
        let result = Box::pin(execution.execute()).await?;
        if let Err(error) = Box::pin(self.observe_attachment_imports(board, cmd, result.events.as_slice())).await {
            tracing::warn!(%error, "attachment import observation will be retried");
        }
        Ok(result)
    }

    pub async fn tenant_board_ids(&self) -> Result<Vec<String>> {
        let mut boards = self
            .stream
            .info_with_subjects("trogonai.board.v1.events.*.board.*")
            .await?;
        let mut ids = Vec::new();
        while let Some(subject) = boards.next().await {
            let (subject, _) = subject?;
            let (_, id) = subject.rsplit_once('.').context("invalid board subject")?;
            board_id(id)?;
            ensure!(
                subject == format!("trogonai.board.v1.events.{id}.board.{id}"),
                "invalid board aggregate subject"
            );
            ids.push(id.to_owned());
        }
        Ok(ids)
    }

    pub async fn board_state(&self, board: &str) -> Result<Board> {
        self.state::<Board, BoardEvent>(board, Family::Board, board).await
    }

    pub async fn thread_state(&self, board: &str, thread: &str) -> Result<ThreadState> {
        thread_id(thread)?;
        let result = Box::pin(self.state::<ThreadState, ThreadEvent>(board, Family::Thread, thread)).await;
        match result {
            Err(e)
                if e.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<aggregate::ReadError>(),
                        Some(aggregate::ReadError::Resolve(
                            ResolveError::Displaced | ResolveError::Deleted
                        ))
                    ) || matches!(
                        cause.downcast_ref::<ResolveError>(),
                        Some(ResolveError::Displaced | ResolveError::Deleted)
                    )
                }) =>
            {
                Ok(ThreadState::default())
            }
            other => other,
        }
    }

    async fn state<S, E>(&self, board: &str, family: Family, id: &str) -> Result<S>
    where
        S: Default + Evolve<E> + StateSnapshot,
        S::Payload: SnapshotPayloadDecode + SnapshotPayloadEncode + SnapshotType,
        E: EventDecode,
        <S::Payload as SnapshotPayloadDecode>::Error: std::error::Error + Send + Sync + 'static,
        <S::Payload as SnapshotPayloadEncode>::Error: std::error::Error + Send + Sync + 'static,
        <S::Payload as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
        <S as Evolve<E>>::Error: std::error::Error + Send + Sync + 'static,
        E::Error: std::error::Error + Send + Sync + 'static,
    {
        Ok(self.state_at::<S, E>(board, family, id).await?.0)
    }

    async fn state_at<S, E>(&self, board: &str, family: Family, id: &str) -> Result<(S, u64)>
    where
        S: Default + Evolve<E> + StateSnapshot,
        S::Payload: SnapshotPayloadDecode + SnapshotPayloadEncode + SnapshotType,
        E: EventDecode,
        <S::Payload as SnapshotPayloadDecode>::Error: std::error::Error + Send + Sync + 'static,
        <S::Payload as SnapshotPayloadEncode>::Error: std::error::Error + Send + Sync + 'static,
        <S::Payload as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
        <S as Evolve<E>>::Error: std::error::Error + Send + Sync + 'static,
        E::Error: std::error::Error + Send + Sync + 'static,
    {
        let adapter = self.aggregate(board, family)?;
        let snapshots = self.family_snapshot(board, family);
        let cached = snapshots.load::<S>(id).await;
        let rebuild_snapshot = cached.is_err();
        let (mut position, mut state) = cached
            .ok()
            .flatten()
            .map(|snapshot| (snapshot.position.as_u64(), snapshot.payload))
            .unwrap_or_default();
        let mut processed = 0;
        let mut head = None;
        loop {
            let from = if position == 0 {
                ReadFrom::Beginning
            } else {
                ReadFrom::after(trogon_decider_runtime::StreamPosition::try_new(position)?)?
            };
            let page =
                Box::pin(adapter.read_stream_bounded(ReadStreamRequest { stream_id: id, from }, snapshot::PAGE.get()))
                    .await?;
            let end = *head.get_or_insert_with(|| page.current_position.map_or(0, |p| p.as_u64()));
            if position > end {
                // A restored event stream can predate a rebuildable snapshot.
                state = S::default();
                position = 0;
                continue;
            }
            if position == end {
                break;
            }
            let previous = position;
            for event in page.events {
                if event.stream_position.as_u64() > end {
                    break;
                }
                if matches!(
                    event.event.r#type.as_str(),
                    "issue.transfer_fence" | "issue.deletion_fence"
                ) && matches!(family, Family::Artifacts | Family::Thread)
                {
                    position = event.stream_position.as_u64();
                    continue;
                }
                let EventDecodeOutcome::Decoded(decoded) = event.decode::<E>().context("invalid aggregate event")?
                else {
                    anyhow::bail!("unexpected event type in aggregate stream");
                };
                state = state.evolve(&decoded)?;
                position = event.stream_position.as_u64();
                processed += 1;
            }
            ensure!(position > previous, "aggregate history is incomplete");
            if position == end {
                break;
            }
        }
        if processed >= snapshot::PAGE.get() || (rebuild_snapshot && processed > 0) {
            let _ = snapshots.save(id, position, &state).await;
        }
        Ok((state, position))
    }
}
