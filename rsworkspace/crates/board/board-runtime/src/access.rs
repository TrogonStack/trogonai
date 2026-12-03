use crate::attachments::AttachmentClaims;
use anyhow::{Context, Result};
use board_domain::board::{
    AccessContext, Board, BoardAction, BoardError, BoardEvent, ChannelPattern, Grant, GrantChange, GrantScope,
    GrantWriteError, Grantee, Permission, Permissions, Principal,
};
use std::collections::{BTreeMap, BTreeSet};
use trogon_decider::{Decider, Decision, Events, WritePrecondition};
use trogon_decider_runtime::{ConflictRetryLimit, ExecutionResult, Headers};

use crate::{Family, Store};

mod slack_import;
pub use slack_import::{SlackRootImport, SlackTextEdit};

pub(crate) const WORKFLOW_REPOSITORY_HEADER: &str = "actor-workflow-repository-id";

/// Server-side result of identity verification and a tenant membership lookup.
/// A profile selector must already have passed delegation verification.
#[derive(Clone, Debug)]
pub struct Caller {
    /// Verified credential expiry. Only delegated handles limit durable operations to this deadline.
    pub credential_until: Option<u64>,
    pub access: AccessContext,
    pub can_create_board: bool,
    pub profile: Option<String>,
    pub profile_details: Option<board_domain::thread::ActorProfile>,
}

impl Caller {
    pub fn manages_connector_sync(&self, board: &Board, channel: &ChannelPath) -> bool {
        matches!(self.access.principal, Principal::Person(_))
            && self.profile.is_none()
            && self.access.delegated_cap.is_none()
            && board
                .resolve_board(&self.access)
                .permissions
                .contains(&Permission::Manage)
            && board
                .resolve(&self.access, channel)
                .permissions
                .contains(&Permission::Manage)
    }

    pub fn can_sync(&self, board: &Board, channel: &ChannelPath, key: &str) -> bool {
        let Principal::Workload(workload) = &self.access.principal else {
            return false;
        };
        self.profile.is_none()
            && self.access.delegated_cap.is_none()
            && board.connector_sync_workload(channel, key) == Some(workload)
            && board.resolve(&self.access, channel).allows_reply()
    }

    pub fn owner(&self) -> board_domain::watcher::Owner {
        board_domain::watcher::Owner {
            principal: self.access.principal.clone(),
            github: self.access.github.clone(),
            profile: self.profile.clone(),
            delegated_cap: self.access.delegated_cap.clone(),
            delegated_until: self.access.delegated_cap.as_ref().and(self.credential_until),
        }
    }
    pub fn credential_expires_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        let seconds = self.credential_until?.try_into().ok()?;
        chrono::DateTime::from_timestamp(seconds, 0)
    }

    pub fn actor(&self) -> String {
        actor_id(&self.access.principal, self.profile.as_deref())
    }

    pub fn workflow_repository_id(&self) -> Option<&str> {
        match &self.access.principal {
            Principal::Workload(_) => self
                .access
                .github
                .as_deref()
                .map(|identity| identity.repository_id.as_str()),
            Principal::Person(_) => None,
        }
    }

    fn actor_headers(&self) -> Result<Headers> {
        let actor = self.actor();
        let repository = self.workflow_repository_id().map(|id| (WORKFLOW_REPOSITORY_HEADER, id));
        Ok(Headers::from_entries(
            [("actor", actor.as_str())].into_iter().chain(repository),
        )?)
    }

    pub fn actor_profile(&self) -> Option<board_domain::thread::ActorProfile> {
        match self.access.github.as_deref() {
            Some(identity) => Some(board_domain::thread::ActorProfile::with_workflow(
                self.profile_details.as_ref(),
                &identity.repository,
                &identity.repository_id,
            )),
            None => self.profile_details.clone(),
        }
    }

    pub fn authored_message(&self, author: &str) -> bool {
        let actor = self.actor();
        author == actor
            || (self.profile.is_none() && author.split_once('+').is_some_and(|(principal, _)| principal == actor))
    }
}

pub fn actor_id(principal: &Principal, profile: Option<&str>) -> String {
    let principal: String = match principal {
        Principal::Person(id) | Principal::Workload(id) => id.clone().into(),
    };
    let principal = principal.replace('%', "%25").replace('+', "%2B");
    match profile {
        Some(profile) => format!("{principal}+{profile}"),
        None => principal,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("permission denied")]
    Denied,
    #[error("task ownership or channel management is required")]
    TaskNotOwned,
    #[error(transparent)]
    Board(#[from] BoardError),
}

#[derive(Debug, Clone)]
struct BoardMutation {
    board: String,
    action: BoardAction,
    caller: Caller,
    channel_requires_read: bool,
}

impl Decider for BoardMutation {
    type StreamId = str;
    type State = Board;
    type Event = BoardEvent;
    type DecideError = AccessError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.board
    }

    fn decide(state: &Board, cmd: &Self) -> Result<Decision<Self>, AccessError> {
        let caller = &cmd.caller;
        let access = &caller.access;
        match &cmd.action {
            BoardAction::Create { .. } => {
                if !caller.can_create_board
                    || access
                        .delegated_cap
                        .as_ref()
                        .is_some_and(|p| !p.contains(&Permission::Manage))
                {
                    return Err(AccessError::Denied);
                }
                let mut events = Events::one(state.decide(&cmd.action)?);
                // The grant belongs to the stable principal even when a delegated profile created the board.
                let grant = Grant {
                    id: "creator".into(),
                    grantee: Grantee::Individual(access.principal.clone()),
                    pattern: ChannelPattern::Everywhere,
                    permissions: BTreeSet::from([
                        Permission::Read,
                        Permission::Post,
                        Permission::Label,
                        Permission::Manage,
                        Permission::React,
                    ]),
                };
                events.extend(Events::one(BoardEvent::Granted(grant)));
                Ok(Decision::events(events))
            }
            BoardAction::CreateChannel { path } => {
                let rights = state.resolve(access, path).permissions;
                if !rights.contains(&Permission::Post)
                    || (cmd.channel_requires_read && !rights.contains(&Permission::Read))
                {
                    return Err(AccessError::Denied);
                }
                Ok(Decision::event(state.decide(&cmd.action)?))
            }
            BoardAction::SetConnectorSync(change) => {
                if !caller.manages_connector_sync(state, &change.channel) {
                    return Err(AccessError::Denied);
                }
                Ok(Decision::event(state.decide(&cmd.action)?))
            }
            BoardAction::Grant(_)
            | BoardAction::Revoke { .. }
            | BoardAction::RegisterWatcher(_)
            | BoardAction::RevokeWatcher { .. } => {
                if !state.resolve_board(access).permissions.contains(&Permission::Manage) {
                    return Err(AccessError::Denied);
                }
                Ok(Decision::event(state.decide(&cmd.action)?))
            }
        }
    }
}

struct GrantMutation {
    board: String,
    change: GrantChange,
    access: AccessContext,
    scope: Option<GrantScope>,
    allow_lockout: bool,
    at: i64,
}

impl Decider for GrantMutation {
    type StreamId = str;
    type State = Board;
    type Event = BoardEvent;
    type DecideError = GrantWriteError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.board
    }

    fn decide(state: &Board, command: &Self) -> Result<Decision<Self>, GrantWriteError> {
        let events = state.decide_grant_change(
            &command.access,
            command.scope.as_ref(),
            &command.change,
            command.allow_lockout,
            command.at,
        )?;
        Ok(Decision::events(
            Events::from_vec(events).ok_or(GrantWriteError::Invalid)?,
        ))
    }
}

pub struct GrantRecord {
    pub position: u64,
    pub actor: Option<String>,
    pub workflow_repository_id: Option<String>,
    pub at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Store {
    pub async fn mutate_grants(
        &self,
        board: &str,
        caller: &Caller,
        change: GrantChange,
        scope: Option<GrantScope>,
        allow_lockout: bool,
    ) -> Result<Option<ExecutionResult<Board, BoardEvent>>> {
        let adapter = self.aggregate(board, Family::Board)?;
        let headers = caller.actor_headers()?;
        let command = GrantMutation {
            board: board.into(),
            change,
            access: caller.access.clone(),
            scope,
            allow_lockout,
            at: chrono::Utc::now().timestamp_millis(),
        };
        let result = self
            .snapshot(board)
            .command(&adapter, &command)
            .with_headers(headers)
            .with_conflict_retry(ConflictRetryLimit::try_new(3)?)
            .execute()
            .await;
        match result {
            Ok(committed) => Ok(Some(committed)),
            Err(error) => {
                let error: anyhow::Error = error.into();
                if error.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<GrantWriteError>(),
                        Some(GrantWriteError::AlreadyRevoked)
                    )
                }) {
                    Ok(None)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub async fn grant_inspection(&self, board: &str) -> Result<(Board, BTreeMap<String, GrantRecord>)> {
        let mut state = Board::default();
        let mut grants = BTreeMap::new();
        let history = self
            .aggregate(board, Family::Board)?
            .read_stream(ReadStreamRequest {
                stream_id: board,
                from: ReadFrom::Beginning,
            })
            .await?;
        let mut created = None;
        for record in history.events {
            let EventDecodeOutcome::Decoded(event) = record.decode::<BoardEvent>()? else {
                continue;
            };
            let position = record.stream_position.as_u64();
            match &event {
                BoardEvent::Created { .. } => created = Some(position),
                BoardEvent::Granted(grant) => {
                    let creator =
                        grant.id == "creator" && created.and_then(|position| position.checked_add(1)) == Some(position);
                    let headers = (!creator).then_some(&record.event.headers);
                    grants.insert(
                        grant.id.clone(),
                        GrantRecord {
                            position,
                            actor: headers.and_then(|headers| headers.get_str("actor")).map(str::to_owned),
                            workflow_repository_id: headers
                                .and_then(|headers| headers.get_str(WORKFLOW_REPOSITORY_HEADER))
                                .map(str::to_owned),
                            at: (!creator).then_some(record.recorded_at),
                        },
                    );
                }
                BoardEvent::GrantBundleCreated { grant, at } | BoardEvent::GrantBundleUpdated { grant, at } => {
                    let initial = grants.get(&grant.id).map_or(position, |record| record.position);
                    grants.insert(
                        grant.id.clone(),
                        GrantRecord {
                            position: initial,
                            actor: record.event.headers.get_str("actor").map(str::to_owned),
                            workflow_repository_id: record
                                .event
                                .headers
                                .get_str(WORKFLOW_REPOSITORY_HEADER)
                                .map(str::to_owned),
                            at: chrono::DateTime::from_timestamp_millis(*at),
                        },
                    );
                }
                BoardEvent::Revoked { grant_id } => {
                    grants.remove(grant_id);
                }
                _ => {}
            }
            state.apply(&event);
        }
        Ok((state, grants))
    }

    pub async fn mutate_board(
        &self,
        board: &str,
        caller: &Caller,
        action: BoardAction,
    ) -> Result<ExecutionResult<Board, BoardEvent>> {
        let mut action = action;
        if let BoardAction::RegisterWatcher(watcher) = &mut action {
            if let Some(thread) = &mut watcher.filter.thread {
                *thread = self.resolve_thread_id(board, &caller.access, thread).await?;
                crate::thread_id(thread)?;
            }
            watcher.owner = caller.owner();
        }
        self.execute_board_mutation(BoardMutation {
            board: board.into(),
            action,
            caller: caller.clone(),
            channel_requires_read: false,
        })
        .await
    }

    pub async fn create_vercel_channel(&self, board: &str, caller: &Caller, path: ChannelPath) -> Result<bool> {
        let result = self
            .execute_board_mutation(BoardMutation {
                board: board.into(),
                action: BoardAction::CreateChannel { path },
                caller: caller.clone(),
                channel_requires_read: true,
            })
            .await;
        match result {
            Ok(_) => Ok(true),
            Err(error)
                if error.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<AccessError>(),
                        Some(AccessError::Board(BoardError::ChannelExists))
                    )
                }) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    async fn execute_board_mutation(&self, cmd: BoardMutation) -> Result<ExecutionResult<Board, BoardEvent>> {
        let adapter = self.aggregate(&cmd.board, Family::Board)?;
        let headers = cmd.caller.actor_headers()?;
        Ok(self
            .snapshot(&cmd.board)
            .command(&adapter, &cmd)
            .with_headers(headers)
            .with_conflict_retry(ConflictRetryLimit::try_new(3)?)
            .execute()
            .await?)
    }
}

use crate::feed::Cursor;
use board_domain::board::ChannelPath;
use board_domain::task::{TaskCommand, TaskStatus, VercelTaskCommand, VercelTaskStart, valid_vercel_assignee};
use board_domain::thread::{
    ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState, VERCEL_POST_KEY_PREFIX, VercelTaskRoot,
};
use trogon_decider_runtime::{EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead};

#[derive(Debug, Default)]
pub struct TaskActionAccess {
    pub can_claim: bool,
    pub can_manage_lease: bool,
    pub can_assign: bool,
    pub can_edit_needs: bool,
    pub can_complete: bool,
    pub can_block: bool,
    pub can_unblock: bool,
    pub can_reopen: bool,
    pub can_cancel: bool,
}

fn native_task_write_access(rights: &Permissions, locked: bool) -> bool {
    rights.contains(&Permission::Read)
        && rights.contains(&Permission::Post)
        && (!locked || rights.contains(&Permission::Manage))
}

fn native_task_configuration_access(
    rights: &Permissions,
    locked: bool,
    root_author: Option<&str>,
    actor: &str,
) -> bool {
    rights.contains(&Permission::Read)
        && (rights.contains(&Permission::Manage)
            || (!locked && rights.contains(&Permission::Post) && root_author == Some(actor)))
}

#[derive(Debug)]
pub struct WriteReceipt {
    pub thread_id: String,
    pub message_id: String,
    pub revision: u64,
    pub cursor: Cursor,
    pub lease: Option<board_domain::task::Lease>,
}

impl WriteReceipt {
    fn from_event(board: &str, event: &ThreadEvent, sequence: u64) -> Self {
        Self {
            thread_id: event.thread_id.clone(),
            message_id: event.message.id.clone(),
            revision: event.message.revision,
            cursor: Cursor::at(board, sequence),
            lease: event.task.as_ref().and_then(|task| match task.status() {
                board_domain::task::TaskStatus::Claimed { lease } => Some(lease.clone()),
                _ => None,
            }),
        }
    }
}

enum MessageWrite {
    Native(AttachmentClaims),
    Vercel(AttachmentClaims),
    Scheduled(AttachmentClaims),
}

pub fn can_edit_message(permissions: &Permissions, locked: bool, actor: &str, author: Option<&str>) -> bool {
    permissions.contains(&Permission::Read)
        && (permissions.contains(&Permission::Manage)
            || (!locked && permissions.contains(&Permission::Post) && author == Some(actor)))
}

pub fn can_label_message(permissions: &Permissions, locked: bool) -> bool {
    permissions.contains(&Permission::Read)
        && permissions.contains(&Permission::Label)
        && (!locked || permissions.contains(&Permission::Manage))
}

impl Store {
    /// Cache keys include every input to the precedence resolver, including the
    /// board stream revision and the freshly checked SpiceDB memberships.
    pub async fn channel_access(
        &self,
        board: &str,
        caller: &AccessContext,
        channel: &ChannelPath,
    ) -> Result<board_domain::board::AccessDecision> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest, Sha256};
        use trogon_decider_nats::{StreamSubject, subject_current_position};
        crate::board_id(board)?;
        let subject = StreamSubject::new(format!("board.v1.events.{board}.board.{board}"))?;
        let position = subject_current_position(self.stream(), &subject)
            .await?
            .map(|p| p.as_u64())
            .unwrap_or_default();
        let inputs = serde_json::to_vec(&(
            board,
            position,
            channel,
            &caller.principal,
            &caller.github,
            &caller.groups,
            &caller.role_cap,
            &caller.delegated_cap,
        ))?;
        let key = URL_SAFE_NO_PAD.encode(Sha256::digest(inputs));
        if let Ok(Some(bytes)) = self.access_cache.get(&key).await
            && let Ok(decision) = serde_json::from_slice(&bytes)
        {
            return Ok(decision);
        }
        let decision = self.board_state(board).await?.resolve(caller, channel);
        // Losing a cache write may add a replay, and cannot grant access.
        let _ = self.access_cache.put(key, serde_json::to_vec(&decision)?.into()).await;
        Ok(decision)
    }

    pub async fn read_thread(&self, board: &str, caller: &Caller, thread: &str) -> Result<ThreadState> {
        let (state, _) = self.read_thread_with_permissions(board, caller, thread).await?;
        Ok(state)
    }

    pub async fn read_thread_with_permissions(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
    ) -> Result<(ThreadState, Permissions)> {
        let state = self.thread_state(board, thread).await?;
        let channel: ChannelPath = state.channel.as_ref().ok_or(ThreadError::NoThread)?.parse()?;
        let permissions = self.channel_access(board, &caller.access, &channel).await?.permissions;
        if !permissions.contains(&Permission::Read) {
            return Err(AccessError::Denied.into());
        }
        Ok((state, permissions))
    }

    pub async fn native_task_access(
        &self,
        board: &str,
        caller: &Caller,
        state: &ThreadState,
        permissions: &Permissions,
    ) -> Result<Option<TaskActionAccess>> {
        let Some((task, root)) = state.task.as_ref().zip(state.root()) else {
            return Ok(None);
        };
        if root.is_deleted() {
            return Ok(Some(TaskActionAccess::default()));
        }
        let actor = caller.actor();
        let locked = state.conversation.locked;
        let workload = matches!(caller.access.principal, Principal::Workload(_));
        let can_write = native_task_write_access(permissions, locked);
        let can_use_lease = can_write && (!task.workload_only() || workload);
        let can_claim = can_use_lease
            && task.can_claim(&actor)
            && self
                .linked_task_claims(board, std::slice::from_ref(&root.id), &actor, workload)
                .await?
                .is_empty();
        let can_manage_lease = can_use_lease
            && task.lease_is_workload.is_none_or(|kind| kind == workload)
            && task.can_manage_native_lease(&actor, crate::tasks::clock_ms()?);
        let can_configure = native_task_configuration_access(permissions, locked, Some(&root.author), &actor);
        let can_complete = if let TaskStatus::Claimed { lease } = task.status()
            && can_manage_lease
        {
            match self
                .authorize_work_finish(board, caller, &root.id, &TaskCommand::Complete { epoch: lease.epoch })
                .await
            {
                Ok(()) => true,
                Err(error)
                    if matches!(error.downcast_ref(), Some(AccessError::Denied))
                        || matches!(error.downcast_ref(), Some(board_domain::issue::IssueError::Invalid(_))) =>
                {
                    false
                }
                Err(error) => return Err(error),
            }
        } else {
            false
        };
        let terminal = matches!(
            task.status(),
            TaskStatus::Completed | TaskStatus::Failed { .. } | TaskStatus::Canceled
        );
        Ok(Some(TaskActionAccess {
            can_claim,
            can_manage_lease,
            can_assign: can_configure && !terminal,
            can_edit_needs: can_configure && task.can_edit_needs(),
            can_complete,
            can_block: can_manage_lease
                || (can_write && matches!(task.status(), TaskStatus::Created | TaskStatus::Ready)),
            can_unblock: can_write && matches!(task.status(), TaskStatus::Blocked { .. }),
            can_reopen: can_configure && terminal,
            can_cancel: can_configure && !terminal,
        }))
    }

    pub async fn write_message(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: Option<String>,
        action: ThreadAction,
    ) -> Result<WriteReceipt> {
        Box::pin(self.write_message_with_attachments(board, caller, thread, key, action, Vec::new())).await
    }

    pub async fn write_message_with_attachments(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: Option<String>,
        action: ThreadAction,
        ids: Vec<String>,
    ) -> Result<WriteReceipt> {
        anyhow::ensure!(
            !key.as_deref().is_some_and(|k| k.starts_with("board.")),
            crate::InvalidRequest("reserved idempotency key")
        );
        let mode = MessageWrite::Native(AttachmentClaims {
            ids,
            same_channel_only: true,
        });
        Box::pin(self.apply_message_write(board, caller, thread, key, action, mode)).await
    }

    pub async fn write_vercel_message(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        client_id: Option<String>,
        action: ThreadAction,
    ) -> Result<WriteReceipt> {
        Box::pin(self.write_vercel_message_with_attachments(
            board,
            caller,
            thread,
            client_id,
            action,
            AttachmentClaims::default(),
        ))
        .await
    }

    pub async fn write_vercel_message_with_attachments(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        client_id: Option<String>,
        action: ThreadAction,
        attachments: AttachmentClaims,
    ) -> Result<WriteReceipt> {
        let key = client_id.map(|id| format!("{VERCEL_POST_KEY_PREFIX}{id}"));
        let is_mutation = matches!(
            action,
            ThreadAction::Edit { .. }
                | ThreadAction::Delete { .. }
                | ThreadAction::React { .. }
                | ThreadAction::VercelLabels { .. }
                | ThreadAction::VercelTask { .. }
                | ThreadAction::StartVercelTask { root: None, .. }
        );
        Box::pin(self.apply_message_write(board, caller, thread, key, action, MessageWrite::Vercel(attachments)))
            .await
            .map_err(|error| {
                use trogon_decider_nats::JetStreamStoreError;
                if is_mutation
                    && error.chain().any(|cause| {
                        matches!(
                            cause.downcast_ref::<JetStreamStoreError<crate::ResolveError>>(),
                            Some(JetStreamStoreError::OptimisticConcurrencyConflict(_))
                        )
                    })
                {
                    ThreadError::RevisionConflict.into()
                } else {
                    error
                }
            })
    }

    pub async fn write_watcher_message(
        &self,
        board: &str,
        caller: &Caller,
        watcher_id: &str,
        thread: &str,
        key: Option<String>,
        action: ThreadAction,
    ) -> Result<WriteReceipt> {
        let state = self.board_state(board).await?;
        let watcher = state.watchers().get(watcher_id).ok_or(AccessError::Denied)?;
        anyhow::ensure!(
            watcher.owner.principal == caller.access.principal && watcher.owner.profile == caller.profile,
            AccessError::Denied
        );
        let mut caller = caller.clone();
        let now = crate::handles::now()?;
        anyhow::ensure!(
            !watcher.owner.delegated_until.is_some_and(|expiry| expiry <= now),
            AccessError::Denied
        );
        if let Some(allowed) = &watcher.owner.delegated_cap {
            caller.access = caller.access.narrow(allowed);
        }
        let key = key.unwrap_or_else(|| ulid::Ulid::new().to_string());
        Box::pin(self.write_system_message(
            board,
            &caller,
            thread,
            Some(format!("board.watcher.{watcher_id}.{key}")),
            action,
        ))
        .await
    }

    pub(crate) async fn write_system_message(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: Option<String>,
        action: ThreadAction,
    ) -> Result<WriteReceipt> {
        self.write_system_message_with_attachments(board, caller, thread, key, action, Vec::new())
            .await
    }

    pub(crate) async fn write_system_message_with_attachments(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: Option<String>,
        action: ThreadAction,
        ids: Vec<String>,
    ) -> Result<WriteReceipt> {
        let mode = MessageWrite::Native(AttachmentClaims {
            ids,
            same_channel_only: true,
        });
        Box::pin(self.apply_message_write(board, caller, thread, key, action, mode)).await
    }

    pub(crate) async fn write_scheduled_message_with_attachments(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: String,
        action: ThreadAction,
        attachments: AttachmentClaims,
    ) -> Result<WriteReceipt> {
        Box::pin(self.apply_message_write(
            board,
            caller,
            thread,
            Some(key),
            action,
            MessageWrite::Scheduled(attachments),
        ))
        .await
    }

    async fn apply_message_write(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: Option<String>,
        mut action: ThreadAction,
        mode: MessageWrite,
    ) -> Result<WriteReceipt> {
        let is_creation = matches!(
            &action,
            ThreadAction::Post { .. }
                | ThreadAction::CreateTask { .. }
                | ThreadAction::StartVercelTask { root: Some(_), .. }
        );
        if is_creation && self.is_issue_conversation(board, thread).await? {
            return Err(ThreadError::ThreadExists.into());
        }
        let current = if thread.is_empty() && is_creation {
            ThreadState::default()
        } else {
            self.thread_state(board, thread).await?
        };
        let channel: ChannelPath = match &action {
            ThreadAction::Post { channel, .. }
            | ThreadAction::CreateTask { channel, .. }
            | ThreadAction::StartVercelTask {
                root: Some(VercelTaskRoot { channel, .. }),
                ..
            } => channel.parse()?,
            _ => current.channel.as_ref().ok_or(AccessError::Denied)?.parse()?,
        };
        let actor = caller.actor();
        let state = self.board_state(board).await?;
        let rights = state.resolve(&caller.access, &channel).permissions;
        if matches!(&mode, MessageWrite::Vercel(_)) {
            anyhow::ensure!(
                rights.contains(&Permission::Read) && !self.is_issue_conversation(board, thread).await?,
                if is_creation {
                    AccessError::Denied.into()
                } else {
                    anyhow::Error::from(ThreadError::NoMessage)
                }
            );
            let permitted = match &action {
                ThreadAction::Post { labels, .. }
                | ThreadAction::Reply { labels, .. }
                | ThreadAction::CreateTask { labels, .. } => {
                    rights.contains(&Permission::Post) && (labels.is_empty() || rights.contains(&Permission::Label))
                }
                ThreadAction::StartVercelTask {
                    root: Some(root),
                    start,
                } => {
                    rights.contains(&Permission::Post)
                        && ((root.labels.is_empty() && start.claim.is_none()) || rights.contains(&Permission::Label))
                }
                ThreadAction::StartVercelTask { root: None, .. } => rights.contains(&Permission::Label),
                ThreadAction::Edit { id, .. } | ThreadAction::Delete { id, .. } => {
                    rights.contains(&Permission::Post)
                        && current
                            .messages
                            .get(id)
                            .is_some_and(|message| caller.authored_message(&message.author))
                }
                ThreadAction::React { .. } => rights.contains(&Permission::React),
                ThreadAction::VercelLabels { .. }
                | ThreadAction::AttachTask
                | ThreadAction::VercelTask {
                    command: VercelTaskCommand::Claim { .. },
                    ..
                } => rights.contains(&Permission::Label),
                ThreadAction::VercelTask {
                    command:
                        VercelTaskCommand::Reopen
                        | VercelTaskCommand::Cancel { .. }
                        | VercelTaskCommand::Block { proof: None, .. }
                        | VercelTaskCommand::Unblock
                        | VercelTaskCommand::Assign { .. }
                        | VercelTaskCommand::SetNeeds { .. },
                    ..
                } => {
                    let managing = rights.contains(&Permission::Manage);
                    let assignee = match &action {
                        ThreadAction::VercelTask {
                            command: VercelTaskCommand::Assign { assignee },
                            ..
                        } => assignee.as_deref(),
                        _ => None,
                    };
                    if !managing || assignee.is_some() {
                        let origin = Box::pin(self.read_thread_history(board, caller, thread))
                            .await?
                            .task_origin;
                        anyhow::ensure!(
                            managing
                                || ((rights.contains(&Permission::Post) || rights.contains(&Permission::Label))
                                    && origin
                                        .as_ref()
                                        .is_some_and(|origin| caller.authored_message(&origin.actor))),
                            AccessError::TaskNotOwned,
                        );
                        if let Some(assignee) = assignee {
                            anyhow::ensure!(
                                origin.is_some_and(|origin| valid_vercel_assignee(&origin.actor, assignee)),
                                crate::InvalidRequest("assignee must be one of the task owner's profiles"),
                            );
                        }
                    }
                    true
                }
                ThreadAction::VercelTask { .. } => true,
                _ => false,
            };
            anyhow::ensure!(permitted, AccessError::Denied);
            if let ThreadAction::React { message, .. } = &action
                && current
                    .messages
                    .get(message)
                    .is_some_and(|message| message.is_deleted())
            {
                return Err(ThreadError::Deleted.into());
            }
        }
        if current.conversation.locked && !rights.contains(&Permission::Manage) {
            return Err(ThreadError::Locked.into());
        }
        let allowed = match &action {
            ThreadAction::React { .. } => {
                rights.contains(&Permission::Read)
                    && rights.contains(&Permission::React)
                    && !self.is_issue_conversation(board, thread).await?
            }
            ThreadAction::Collaborate(change) => {
                rights.contains(&Permission::Read)
                    && if change.needs_management() {
                        rights.contains(&Permission::Manage)
                    } else {
                        rights.contains(&Permission::Post)
                    }
            }

            ThreadAction::Post { .. } | ThreadAction::CreateTask { .. } => rights.contains(&Permission::Post),
            ThreadAction::Labels { .. } => can_label_message(&rights, current.conversation.locked),
            ThreadAction::Edit { id, .. } | ThreadAction::Delete { id, .. } => can_edit_message(
                &rights,
                current.conversation.locked,
                &actor,
                current.messages.get(id).map(|message| message.author.as_str()),
            ),
            ThreadAction::AttachTask | ThreadAction::HandoffTask { .. } => {
                rights.contains(&Permission::Read)
                    && (rights.contains(&Permission::Manage)
                        || (rights.contains(&Permission::Post)
                            && current.root().is_some_and(|root| root.author == actor)))
            }
            ThreadAction::Reply { .. } => rights.contains(&Permission::Read) && rights.contains(&Permission::Post),
            ThreadAction::ClaimReady { .. }
            | ThreadAction::ImportSlackRoot { .. }
            | ThreadAction::ImportSlackReply { .. }
            | ThreadAction::VercelTask { .. }
            | ThreadAction::EditTaskRoot { .. }
            | ThreadAction::StartVercelTask { .. }
            | ThreadAction::VercelLabels { .. } => false,
            ThreadAction::Task {
                command: TaskCommand::Expire { .. } | TaskCommand::DependencyChanged { .. },
                ..
            } => false,
            ThreadAction::Task {
                command:
                    TaskCommand::Assign { .. } | TaskCommand::SetNeeds { .. } | TaskCommand::Cancel | TaskCommand::Reopen,
                ..
            } => native_task_configuration_access(
                &rights,
                current.conversation.locked,
                current.root().map(|root| root.author.as_str()),
                &actor,
            ),
            ThreadAction::Task { .. } => native_task_write_access(&rights, current.conversation.locked),
        };
        if !matches!(&mode, MessageWrite::Vercel(_)) && !allowed {
            return Err(AccessError::Denied.into());
        }
        if matches!(
            &action,
            ThreadAction::Task {
                command: TaskCommand::Claim { .. },
                ..
            } | ThreadAction::VercelTask {
                command: VercelTaskCommand::Claim { .. },
                ..
            }
        ) {
            let denied = self
                .linked_task_claims(
                    board,
                    &[thread.to_owned()],
                    &actor,
                    matches!(caller.access.principal, Principal::Workload(_)),
                )
                .await?;
            anyhow::ensure!(denied.is_empty(), AccessError::Denied);
        }
        if let ThreadAction::Task {
            command: command @ (TaskCommand::Complete { .. } | TaskCommand::FinishReview { .. }),
            ..
        } = &action
        {
            self.authorize_work_finish(board, caller, thread, command).await?;
        }
        if let ThreadAction::VercelTask {
            command: VercelTaskCommand::Complete { epoch, .. },
            ..
        } = &action
        {
            self.authorize_work_finish(board, caller, thread, &TaskCommand::Complete { epoch: *epoch })
                .await?;
        }
        let reconcile_work = matches!(
            &action,
            ThreadAction::Task {
                command: TaskCommand::Complete { .. }
                    | TaskCommand::FinishReview { .. }
                    | TaskCommand::Fail { .. }
                    | TaskCommand::Cancel
                    | TaskCommand::Assign { .. },
                ..
            } | ThreadAction::VercelTask {
                command: VercelTaskCommand::Complete { .. }
                    | VercelTaskCommand::Fail { .. }
                    | VercelTaskCommand::Assign { .. },
                ..
            } | ThreadAction::Delete { .. }
        );
        match &mut action {
            ThreadAction::StartVercelTask { start, .. } => {
                start.completed.clear();
                for dependency in &start.needs {
                    let state = self.read_thread(board, caller, dependency).await?;
                    if state
                        .task
                        .as_ref()
                        .is_some_and(|task| task.status() == &TaskStatus::Completed)
                    {
                        start.completed.insert(dependency.clone());
                    }
                }
            }
            ThreadAction::CreateTask { needs, .. }
            | ThreadAction::Task {
                command: TaskCommand::SetNeeds { needs, .. },
                ..
            }
            | ThreadAction::VercelTask {
                command: VercelTaskCommand::SetNeeds { needs, .. },
                ..
            } => {
                for dependency in needs.iter() {
                    self.read_thread(board, caller, dependency).await?;
                }
            }
            _ => {}
        }
        if let ThreadAction::Reply { id, .. } = &action
            && !id.is_empty()
        {
            anyhow::ensure!(super::valid_id(id, "msg-"), "invalid reply message id");
        }
        if let ThreadAction::Task { now_ms, .. } | ThreadAction::VercelTask { now_ms, .. } = &mut action {
            *now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?;
        }
        if let ThreadAction::StartVercelTask {
            start: VercelTaskStart { claim: Some(claim), .. },
            ..
        } = &mut action
        {
            claim.now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?;
        }
        let preserve_attachments = if let MessageWrite::Native(attachments) = &mode
            && attachments.ids.is_empty()
            && let ThreadAction::Edit { id, if_revision, .. } = &mut action
            && let Some(message) = current.messages.get(id)
            && let Some(original) = &message.content
            && !original.attachments.is_empty()
        {
            *if_revision = Some(if_revision.unwrap_or(message.revision));
            Some(original.attachments.clone())
        } else {
            None
        };
        if let ThreadAction::Post { content, .. }
        | ThreadAction::Reply { content, .. }
        | ThreadAction::CreateTask { content, .. }
        | ThreadAction::StartVercelTask {
            root: Some(VercelTaskRoot { content, .. }),
            ..
        }
        | ThreadAction::Edit { content, .. } = &mut action
        {
            anyhow::ensure!(
                content.attachments.is_empty(),
                crate::InvalidRequest("message attachments require verified upload IDs")
            );
            if let MessageWrite::Vercel(attachments) | MessageWrite::Scheduled(attachments) = &mode {
                anyhow::ensure!(
                    content.blocks.is_empty(),
                    crate::InvalidRequest("Vercel schema blocks belong in Markdown")
                );
                self.board_schemas.check_markdown(board, &content.markdown).await?;
                content.attachments = self
                    .attachments_for_message(board, caller, &channel, attachments)
                    .await?;
            } else if let MessageWrite::Native(attachments) = &mode {
                content.attachments = match preserve_attachments {
                    Some(original) => original,
                    None if !attachments.ids.is_empty() => {
                        self.attachments_for_message(board, caller, &channel, attachments)
                            .await?
                    }
                    None => Vec::new(),
                };
            }
        }
        if matches!(&mode, MessageWrite::Vercel(_))
            && let ThreadAction::Edit {
                id,
                if_revision,
                content,
            } = &mut action
            && id == thread
        {
            let revision = current.root().ok_or(ThreadError::NoMessage)?.revision;
            anyhow::ensure!(
                if_revision.is_none_or(|expected| expected == revision),
                ThreadError::RevisionConflict
            );
            *if_revision = Some(revision);
            if current.task.is_some() {
                let history = Box::pin(self.read_thread_history(board, caller, thread)).await?;
                anyhow::ensure!(
                    history.state.root().is_some_and(|root| root.revision == revision),
                    ThreadError::RevisionConflict
                );
                let origin = history.task_origin.ok_or(ThreadError::NoTask)?;
                if !caller.authored_message(&origin.actor) {
                    action = ThreadAction::EditTaskRoot {
                        id: std::mem::take(id),
                        if_revision: revision,
                        content: std::mem::take(content),
                    };
                }
            }
        }
        let command = ThreadCommand {
            actor_profile: caller.actor_profile(),
            actor_is_workload: matches!(caller.access.principal, Principal::Workload(_)),
            can_write_locked: rights.contains(&Permission::Manage),
            thread_id: thread.into(),
            actor: actor.clone(),
            idempotency_key: key.clone(),
            action,
        };
        let command = self.bind_request(board, command, &current).await?;
        let thread = command.thread_id.as_str();
        let result = match Box::pin(self.thread(board, &command)).await {
            Ok(result) => {
                let event = result.events.as_slice().last().context("missing thread event")?;
                WriteReceipt::from_event(board, event, result.stream_position.as_u64())
            }
            Err(error) => {
                let Some(key) = key.as_deref() else {
                    return Err(error);
                };
                let already_applied = error.chain().any(|e| {
                    matches!(
                        e.downcast_ref::<ThreadError>(),
                        Some(ThreadError::AlreadyApplied { .. })
                    )
                });
                if !already_applied
                    && !matches!(
                        self.thread_state(board, thread).await?.decide(&command),
                        Err(ThreadError::AlreadyApplied { .. })
                    )
                {
                    return Err(error);
                }
                self.original_receipt(board, thread, &actor, key).await?
            }
        };
        if is_creation && !state.channels().contains(&channel) {
            self.record_channel(board, channel, &actor).await?;
        }
        if reconcile_work {
            Box::pin(self.reconcile_task_work(board, thread, &actor)).await?;
        }
        Ok(result)
    }

    pub async fn claim_receipt(&self, board: &str, thread: &str, actor: &str, key: &str) -> Result<WriteReceipt> {
        self.original_receipt(board, thread, actor, &format!("board.claim-next.{key}"))
            .await
    }

    async fn original_receipt(&self, board: &str, thread: &str, actor: &str, key: &str) -> Result<WriteReceipt> {
        let history = self
            .aggregate(board, Family::Thread)?
            .read_stream(ReadStreamRequest {
                stream_id: thread,
                from: ReadFrom::Beginning,
            })
            .await?;
        for record in history.events {
            if let EventDecodeOutcome::Decoded(event) = record.decode::<ThreadEvent>()?
                && event.actor == actor
                && event.receipt.as_ref().is_some_and(|r| r.key == key)
            {
                return Ok(WriteReceipt::from_event(board, &event, record.stream_position.as_u64()));
            }
        }
        anyhow::bail!("stored idempotency receipt is missing")
    }

    pub(crate) async fn record_channel(&self, board: &str, path: ChannelPath, actor: &str) -> Result<()> {
        let command = board_domain::board::BoardCommand {
            board_id: board.into(),
            action: BoardAction::CreateChannel { path: path.clone() },
        };
        let adapter = self.aggregate(board, Family::Board)?;
        let result = self
            .snapshot(board)
            .command(&adapter, &command)
            .with_headers(Headers::from_entries([("actor", actor)])?)
            .with_conflict_retry(ConflictRetryLimit::try_new(3)?)
            .execute()
            .await;
        if let Err(error) = result
            && !self.board_state(board).await?.channels().contains(&path)
        {
            return Err(error.into());
        }
        Ok(())
    }
}
