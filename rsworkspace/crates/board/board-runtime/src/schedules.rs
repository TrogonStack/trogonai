use crate::{
    Family, Store,
    access::{AccessError, Caller, actor_id},
    board_id, thread_id, valid_id,
};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use board_domain::{
    board::{ChannelPath, ChannelPattern, GrantScope, Permission, Permissions},
    schedule::{
        ScheduleCancellation, ScheduleCancellationReason, ScheduleCommand, ScheduleError, ScheduleEvent, ScheduleSpec,
        ScheduleState, ScheduleStatus, ScheduleTarget, ScheduleView, VercelSchedule,
    },
    thread::ThreadAction,
    watcher::Owner,
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_decider_runtime::{CommandExecution, Headers, ReadFrom, ReadStreamRequest, StreamRead};
use trogon_scheduler_domain::{
    CreateSchedule,
    domain::{Delivery, MessageContent, Schedule, ScheduleEventStatus, ScheduleMessage},
};

#[derive(Clone)]
pub struct Schedules {
    store: Store,
    timers: trogon_scheduler::Store,
    repaired: std::sync::Arc<tokio::sync::Mutex<u64>>,
}

pub struct VercelScheduleOptions {
    pub no_sync: bool,
    pub scope: Option<GrantScope>,
    pub attachment_ids: Vec<String>,
}

fn scoped_caller(caller: &Caller, scope: &GrantScope, channel: &ChannelPath) -> Caller {
    let target = ChannelPattern::Exact(channel.clone());
    let cap = scope
        .iter()
        .filter_map(|(pattern, permissions)| pattern.rank_at(&target).map(|rank| (rank, permissions)))
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, permissions)| permissions);
    let mut restricted = caller.clone();
    restricted.access = caller.access.narrow(cap.unwrap_or(&Permissions::new()));
    restricted.can_create_board = false;
    restricted
}

#[derive(serde::Deserialize)]
struct TimerTarget {
    board: String,
    schedule: String,
    due_at_ms: u64,
}

const VERCEL_OCCURRENCE: &str = "board.schedule.vercel.";

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ScheduleOccurrence {
    pub id: String,
    pub n: u64,
    pub no_sync: bool,
}

pub(crate) async fn occurrence_header(store: &Store, board: &str, key: Option<&str>) -> Result<Option<String>> {
    let Some((id, _)) = key
        .and_then(|key| key.strip_prefix(VERCEL_OCCURRENCE))
        .and_then(|key| key.split_once('.'))
    else {
        return Ok(None);
    };
    let view = Schedules::load(store, board, id).await?;
    view.vercel
        .map(|vercel| {
            serde_json::to_string(&ScheduleOccurrence {
                id: view.id,
                n: view.delivered,
                no_sync: vercel.no_sync,
            })
        })
        .transpose()
        .map_err(Into::into)
}

fn occurrence_id(board: &str, id: &str, due: u64) -> ulid::Ulid {
    let digest = Sha256::digest(format!("{board}/{id}/{due}"));
    let mut bytes = [0; 16];
    bytes[..6].copy_from_slice(&due.to_be_bytes()[2..]);
    bytes[6..].copy_from_slice(&digest[..10]);
    ulid::Ulid::from_bytes(bytes)
}

impl Schedules {
    pub async fn open(store: &Store) -> Result<Self> {
        Ok(Self {
            store: store.clone(),
            repaired: Default::default(),
            timers: Box::pin(trogon_scheduler::connect_store(store.js.client())).await?,
        })
    }

    /// Repair the gap between a Board aggregate append and its native scheduler command.
    async fn repair_timers(&self) -> Result<()> {
        let mut last = self.repaired.lock().await;
        let start_sequence = last.checked_add(1).context("schedule projection exhausted")?;
        let consumer = self
            .store
            .stream()
            .create_consumer(pull::OrderedConfig {
                filter_subject: "board.v1.events.*.schedule.*".into(),
                headers_only: true,
                deliver_policy: DeliverPolicy::ByStartSequence { start_sequence },
                ..Default::default()
            })
            .await?;
        let count = consumer.cached_info().num_pending.min(128);
        if count == 0 {
            return Ok(());
        }
        let mut messages = consumer.messages().await?;
        for _ in 0..count {
            let message = messages.next().await.context("schedule repair consumer ended")??;
            let mut subject = message.subject.as_str().split('.').skip(3);
            let board = subject.next().context("missing board id")?;
            let id = subject.nth(1).context("missing schedule id")?;
            let view = Self::load(&self.store, board, id).await?;
            self.arm(board, &view).await?;
            *last = message
                .info()
                .map_err(|e| anyhow::anyhow!("invalid schedule event metadata: {e}"))?
                .stream_sequence;
        }
        Ok(())
    }

    async fn retire(&self, board: &str, id: &str, due: u64) -> Result<()> {
        use trogon_scheduler_domain::{RemoveSchedule, RemoveScheduleError};
        let timer_id = format!("{:032x}", occurrence_id(board, id, due).0);
        let command = RemoveSchedule::new(timer_id.parse()?);
        match Box::pin(CommandExecution::new(&self.timers.event_store, &command).execute()).await {
            Ok(_)
            | Err(trogon_decider_runtime::CommandError::Decide(
                RemoveScheduleError::ScheduleNotFound { .. } | RemoveScheduleError::ScheduleDeleted { .. },
            )) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Read due one-shot occurrences from the upstream scheduler's KV projection.
    pub async fn due(&self) -> Result<Vec<(String, String)>> {
        self.repair_timers().await?;
        let jobs =
            trogon_scheduler::list_schedules(&self.timers.schedules_bucket, trogon_scheduler::ListSchedules).await?;
        let now = chrono::Utc::now();
        let mut due = Vec::new();
        for job in jobs {
            let trogon_scheduler::ScheduleEventSchedule::At { at } = job.schedule else {
                continue;
            };
            if at > now || job.status != trogon_scheduler::ScheduleEventStatus::Scheduled {
                continue;
            }
            let Ok(target) = serde_json::from_str::<TimerTarget>(job.message.content.as_str()) else {
                continue;
            };
            if !valid_id(&target.board, "brd-")
                || !valid_id(&target.schedule, "sch-")
                || at.timestamp_millis() != i64::try_from(target.due_at_ms)?
                || job.id
                    != format!(
                        "{:032x}",
                        occurrence_id(&target.board, &target.schedule, target.due_at_ms).0
                    )
            {
                continue;
            }
            let view = Self::load(&self.store, &target.board, &target.schedule).await?;
            match view.status {
                ScheduleStatus::Pending { due_at_ms } | ScheduleStatus::Delivering { due_at_ms }
                    if due_at_ms == target.due_at_ms =>
                {
                    due.push((target.board, target.schedule))
                }
                _ => self.retire(&target.board, &target.schedule, target.due_at_ms).await?,
            }
        }
        Ok(due)
    }

    pub(crate) async fn load(store: &Store, board: &str, id: &str) -> Result<ScheduleView> {
        ensure!(valid_id(id, "sch-"), "invalid schedule id");
        store
            .state::<ScheduleState, ScheduleEvent>(board, Family::Schedule, id)
            .await?
            .0
            .ok_or(ScheduleError::Missing.into())
    }

    async fn append(&self, board: &str, id: &str, actor: &str, event: ScheduleEvent) -> Result<ScheduleView> {
        let adapter = self.store.aggregate(board, Family::Schedule)?;
        let cmd = ScheduleCommand { id: id.into(), event };
        CommandExecution::new(&adapter, &cmd)
            .with_headers(Headers::from_entries([("actor", actor)])?)
            .execute()
            .await?
            .state
            .0
            .context("missing schedule after write")
    }

    async fn arm(&self, board: &str, view: &ScheduleView) -> Result<()> {
        let ScheduleStatus::Pending { due_at_ms } = view.status else {
            return Ok(());
        };
        let at =
            chrono::DateTime::from_timestamp_millis(i64::try_from(due_at_ms)?).context("invalid schedule timestamp")?;
        let timer_id = format!("{:032x}", occurrence_id(board, &view.id, due_at_ms).0);
        let payload = serde_json::json!({"board":board,"schedule":view.id,"due_at_ms":due_at_ms}).to_string();
        let matches_timer = |timer: trogon_scheduler::Schedule| -> bool {
            timer.schedule == trogon_scheduler::ScheduleEventSchedule::At { at }
                && matches!(timer.delivery,trogon_scheduler::ScheduleEventDelivery::NatsMessage{ref subject,..} if subject == "board.schedule")
                && timer.message.content.as_str() == payload
                && timer.status == trogon_scheduler::ScheduleEventStatus::Scheduled
        };
        let query = trogon_scheduler::GetSchedule::new(timer_id.parse()?);
        if let Some(timer) = trogon_scheduler::get_schedule(&self.timers.schedules_bucket, query.clone()).await? {
            ensure!(matches_timer(timer), "native timer conflicts with Board occurrence");
            return Ok(());
        }
        let create = CreateSchedule {
            id: timer_id.parse()?,
            status: ScheduleEventStatus::Scheduled,
            schedule: Schedule::At { at },
            delivery: Delivery::nats_event("board.schedule")?,
            message: ScheduleMessage {
                content: MessageContent::json(payload.clone()),
                ..Default::default()
            },
        };
        let result = Box::pin(CommandExecution::new(&self.timers.event_store, &create).execute()).await;
        if let Err(error) = result
            && !trogon_scheduler::get_schedule(&self.timers.schedules_bucket, query)
                .await?
                .is_some_and(matches_timer)
        {
            return Err(error.into());
        }
        Ok(())
    }

    pub async fn create(&self, board: &str, id: &str, caller: &Caller, spec: ScheduleSpec) -> Result<ScheduleView> {
        self.create_with_attachments(board, id, caller, spec, Vec::new()).await
    }

    pub async fn create_with_attachments(
        &self,
        board: &str,
        id: &str,
        caller: &Caller,
        spec: ScheduleSpec,
        attachment_ids: Vec<String>,
    ) -> Result<ScheduleView> {
        self.create_with_metadata(board, id, caller, spec, None, attachment_ids)
            .await
    }

    pub async fn create_vercel(
        &self,
        board: &str,
        id: &str,
        caller: &Caller,
        spec: ScheduleSpec,
        options: VercelScheduleOptions,
    ) -> Result<ScheduleView> {
        let metadata = VercelSchedule {
            no_sync: options.no_sync,
            author_profile: caller.profile_details.clone(),
            scope: options.scope,
        };
        self.create_with_metadata(board, id, caller, spec, Some(metadata), options.attachment_ids)
            .await
    }

    async fn create_with_metadata(
        &self,
        board: &str,
        id: &str,
        caller: &Caller,
        mut spec: ScheduleSpec,
        vercel: Option<VercelSchedule>,
        attachment_ids: Vec<String>,
    ) -> Result<ScheduleView> {
        ensure!(valid_id(id, "sch-"), "invalid schedule id");
        spec.validate()?;
        if let ScheduleTarget::Reply { thread } = &mut spec.target {
            *thread = self.store.resolve_thread_id(board, &caller.access, thread).await?;
        }
        let channel = match &spec.target {
            ScheduleTarget::Post { channel } => channel.clone(),
            ScheduleTarget::Reply { thread } => self
                .store
                .read_thread(board, caller, thread)
                .await?
                .channel
                .context("thread not found")?
                .parse()?,
        };
        let scope = vercel.as_ref().and_then(|metadata| metadata.scope.as_ref());
        let restricted = scope.map(|scope| scoped_caller(caller, scope, &channel));
        let effective = restricted.as_ref().unwrap_or(caller);
        let acl = self.store.board_state(board).await?;
        let rights = acl.resolve(&effective.access, &channel).permissions;
        ensure!(rights.contains(&Permission::Post), AccessError::Denied);
        ensure!(
            spec.content.attachments.is_empty(),
            crate::InvalidRequest("schedule attachments require verified upload IDs")
        );
        if vercel.is_some() {
            ensure!(
                rights.contains(&Permission::Read) && (spec.labels.is_empty() || rights.contains(&Permission::Label)),
                AccessError::Denied
            );
            self.store
                .board_schemas
                .check_markdown(board, &spec.content.markdown)
                .await?;
        }
        if !attachment_ids.is_empty() {
            spec.content.attachments = self
                .store
                .attachments_for_message(
                    board,
                    effective,
                    &channel,
                    &crate::attachments::AttachmentClaims {
                        ids: attachment_ids,
                        same_channel_only: vercel.is_none() || scope.is_some(),
                    },
                )
                .await?;
        }
        let owner = caller.owner();
        // An interrupted timer registration can be completed by resubmitting the same definition.
        let view = match Self::load(&self.store, board, id).await {
            Ok(view) => {
                ensure!(
                    view.owner == owner && view.spec == spec && view.vercel == vercel,
                    "schedule id already exists"
                );
                view
            }
            Err(e) if e.downcast_ref::<ScheduleError>() == Some(&ScheduleError::Missing) => {
                let (thread, action) = action(board, id, spec.first_at_ms, &spec)?;
                self.store.schemas.check_action(&action).await?;
                let state = match spec.target {
                    ScheduleTarget::Post { .. } => board_domain::thread::ThreadState::default(),
                    ScheduleTarget::Reply { .. } => self.store.thread_state(board, &thread).await?,
                };
                state.decide(&board_domain::thread::ThreadCommand {
                    actor_profile: None,
                    actor_is_workload: false,
                    can_write_locked: rights.contains(&Permission::Manage),
                    thread_id: thread,
                    actor: caller.actor(),
                    idempotency_key: None,
                    action,
                })?;
                self.append(
                    board,
                    id,
                    &caller.actor(),
                    ScheduleEvent::Created {
                        id: id.into(),
                        channel,
                        owner,
                        spec: Box::new(spec),
                        vercel: vercel.map(Box::new),
                    },
                )
                .await?
            }
            Err(error) => return Err(error),
        };
        self.arm(board, &view).await?;
        Ok(view)
    }

    pub async fn get(&self, board: &str, id: &str, caller: &Caller) -> Result<ScheduleView> {
        let view = Self::load(&self.store, board, id).await?;
        let rights = self
            .store
            .board_state(board)
            .await?
            .resolve(&caller.access, &view.channel)
            .permissions;
        ensure!(
            rights.contains(&Permission::Read)
                && (view.owner.principal == caller.access.principal || rights.contains(&Permission::Manage)),
            AccessError::Denied
        );
        Ok(view)
    }

    pub async fn cancel(&self, board: &str, id: &str, caller: &Caller) -> Result<ScheduleView> {
        let view = self.get(board, id, caller).await?;
        let rights = self
            .store
            .board_state(board)
            .await?
            .resolve(&caller.access, &view.channel)
            .permissions;
        ensure!(
            rights.contains(&Permission::Manage)
                || (rights.contains(&Permission::Post) && view.owner.principal == caller.access.principal),
            AccessError::Denied
        );
        self.append(board, id, &caller.actor(), ScheduleEvent::Canceled).await
    }

    pub async fn cancel_vercel(
        &self,
        board: &str,
        id: &str,
        caller: &Caller,
        channel_cap: impl FnOnce(&ChannelPath) -> Option<Permissions>,
    ) -> Result<(ScheduleView, bool)> {
        let view = Self::load(&self.store, board, id).await?;
        let state = self.store.board_state(board).await?;
        let cap = channel_cap(&view.channel);
        let narrowed = cap.as_ref().map(|cap| caller.access.narrow(cap));
        let access = narrowed.as_ref().unwrap_or(&caller.access);
        let rights = state.resolve(access, &view.channel).permissions;
        let author = actor_id(&view.owner.principal, view.owner.profile.as_deref());
        if !rights.contains(&Permission::Read)
            || (view.vercel.is_none()
                && view.owner.principal != caller.access.principal
                && !rights.contains(&Permission::Manage))
        {
            return Err(ScheduleError::Missing.into());
        }
        ensure!(
            rights.contains(&Permission::Manage)
                || (rights.contains(&Permission::Post) && caller.authored_message(&author)),
            AccessError::Denied
        );
        if !matches!(
            view.status,
            ScheduleStatus::Pending { .. } | ScheduleStatus::Delivering { .. }
        ) {
            return Ok((view, false));
        }
        let actor = caller.actor();
        let result = self
            .append(
                board,
                id,
                &actor,
                ScheduleEvent::VercelCanceled(ScheduleCancellation {
                    actor: actor.clone(),
                    workflow_repository_id: caller.workflow_repository_id().map(str::to_owned),
                    reason: ScheduleCancellationReason::Canceled,
                }),
            )
            .await;
        match result {
            Ok(view) => Ok((view, true)),
            Err(error)
                if error
                    .chain()
                    .any(|cause| matches!(cause.downcast_ref::<ScheduleError>(), Some(ScheduleError::Inactive))) =>
            {
                Ok((Self::load(&self.store, board, id).await?, false))
            }
            Err(error) => Err(error),
        }
    }

    pub async fn created_at(store: &Store, board: &str, id: &str) -> Result<chrono::DateTime<chrono::Utc>> {
        let records = store
            .aggregate(board, Family::Schedule)?
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: id,
                    from: ReadFrom::Beginning,
                },
                1,
            )
            .await?;
        Ok(records.events.first().ok_or(ScheduleError::Missing)?.recorded_at)
    }

    pub async fn list_vercel(
        store: &Store,
        board: &str,
        caller: &Caller,
        thread: Option<&str>,
        all: bool,
    ) -> Result<Vec<ScheduleView>> {
        let state = store.board_state(board).await?;
        let mut visible = Vec::new();
        for id in Self::schedule_ids(store, board, usize::MAX).await? {
            let view = Self::load(store, board, &id).await?;
            if !all
                && !matches!(
                    view.status,
                    ScheduleStatus::Pending { .. } | ScheduleStatus::Delivering { .. }
                )
            {
                continue;
            }
            if thread.is_some_and(
                |thread| !matches!(&view.spec.target, ScheduleTarget::Reply { thread: target } if target == thread),
            ) {
                continue;
            }
            let rights = state.resolve(&caller.access, &view.channel).permissions;
            if rights.contains(&Permission::Read)
                && (view.vercel.is_some()
                    || view.owner.principal == caller.access.principal
                    || rights.contains(&Permission::Manage))
            {
                visible.push(view);
            }
        }
        visible.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(visible)
    }

    pub async fn ids(&self, board: &str, limit: usize) -> Result<Vec<String>> {
        Self::schedule_ids(&self.store, board, limit).await
    }

    async fn schedule_ids(store: &Store, board: &str, limit: usize) -> Result<Vec<String>> {
        board_id(board)?;
        let prefix = format!("board.v1.events.{board}.schedule.");
        let consumer = store
            .stream()
            .create_consumer(pull::OrderedConfig {
                deliver_policy: DeliverPolicy::LastPerSubject,
                filter_subject: format!("{prefix}*"),
                ..Default::default()
            })
            .await?;
        let count = consumer.cached_info().num_pending.min(limit as u64);
        let mut messages = consumer.messages().await?;
        let mut ids = Vec::new();
        for _ in 0..count {
            let record = messages.next().await.context("schedule index consumer ended")??;
            let id = record
                .subject
                .as_str()
                .strip_prefix(&prefix)
                .context("invalid schedule subject")?;
            ensure!(valid_id(id, "sch-"), "invalid schedule id");
            ids.push(id.into());
        }
        Ok(ids)
    }

    pub async fn list(&self, board: &str, caller: &Caller, limit: usize) -> Result<Vec<ScheduleView>> {
        let mut views = vec![];
        for id in self.ids(board, limit).await? {
            match self.get(board, &id, caller).await {
                Ok(view) => views.push(view),
                Err(error)
                    if error
                        .downcast_ref::<AccessError>()
                        .is_some_and(|e| matches!(e, AccessError::Denied))
                        || error.chain().any(|cause| {
                            matches!(
                                cause.downcast_ref::<board_domain::thread::ThreadError>(),
                                Some(board_domain::thread::ThreadError::Locked)
                            )
                        }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(views)
    }

    /// Can be called from the native scheduler wakeup or from reconciliation after an outage.
    pub async fn step<A>(&self, board: &str, id: &str, authenticate: A) -> Result<ScheduleView>
    where
        A: AsyncFn(&Owner) -> Result<Option<Caller>>,
    {
        let view = Self::load(&self.store, board, id).await?;
        let now = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        let due = match view.status {
            ScheduleStatus::Pending { due_at_ms } if due_at_ms > now => {
                self.arm(board, &view).await?;
                return Ok(view);
            }
            ScheduleStatus::Pending { due_at_ms } | ScheduleStatus::Delivering { due_at_ms } => due_at_ms,
            _ => return Ok(view),
        };
        let revoked = || self.append(board, id, "board.scheduler", ScheduleEvent::AccessRevoked);
        if view.owner.delegated_until.is_some_and(|expiry| now / 1000 >= expiry) {
            return revoked().await;
        }
        let Some(mut caller) = authenticate(&view.owner).await? else {
            return revoked().await;
        };
        ensure!(
            caller.access.principal == view.owner.principal && caller.profile == view.owner.profile,
            "schedule owner identity mismatch"
        );
        if let Some(cap) = &view.owner.delegated_cap {
            caller.access = caller.access.narrow(cap);
        }
        let scope = view.vercel.as_ref().and_then(|metadata| metadata.scope.as_ref());
        if let Some(scope) = scope {
            caller = scoped_caller(&caller, scope, &view.channel);
        }
        let rights = self
            .store
            .board_state(board)
            .await?
            .resolve(&caller.access, &view.channel)
            .permissions;
        if !rights.contains(&Permission::Post)
            || (view.vercel.is_some() && !view.spec.labels.is_empty() && !rights.contains(&Permission::Label))
            || ((view.vercel.is_some() || matches!(&view.spec.target, ScheduleTarget::Reply { .. }))
                && !rights.contains(&Permission::Read))
        {
            return revoked().await;
        }
        if let Some(metadata) = &view.vercel {
            caller.profile_details.clone_from(&metadata.author_profile);
            if let ScheduleTarget::Reply { thread } = &view.spec.target {
                let target = self.store.thread_state(board, thread).await?;
                if scope.is_some() && target.channel.as_deref() != Some(view.channel.as_str()) {
                    return revoked().await;
                }
                if target.root().is_none_or(|message| message.is_deleted()) {
                    return self
                        .append(
                            board,
                            id,
                            "board.scheduler",
                            ScheduleEvent::VercelCanceled(ScheduleCancellation {
                                actor: "board.scheduler".into(),
                                workflow_repository_id: None,
                                reason: ScheduleCancellationReason::ThreadDeleted,
                            }),
                        )
                        .await;
                }
            }
        }
        if matches!(view.status, ScheduleStatus::Pending { .. }) {
            self.append(board, id, &caller.actor(), ScheduleEvent::Started { due_at_ms: due })
                .await?;
        }
        let (thread, mut action) = action(board, id, due, &view.spec)?;
        let key = if view.vercel.is_some() {
            format!("{VERCEL_OCCURRENCE}{id}.{due}")
        } else {
            format!("board.schedule.{id}.{due}")
        };
        let attachments = match &mut action {
            ThreadAction::Post { content, .. } | ThreadAction::Reply { content, .. } => {
                std::mem::take(&mut content.attachments)
            }
            _ => Vec::new(),
        };
        let ids: Vec<_> = attachments.into_iter().map(|attachment| attachment.id).collect();
        let result = if view.vercel.is_some() && !ids.is_empty() {
            Box::pin(self.store.write_scheduled_message_with_attachments(
                board,
                &caller,
                &thread,
                key,
                action,
                crate::attachments::AttachmentClaims {
                    ids,
                    same_channel_only: scope.is_some(),
                },
            ))
            .await
        } else {
            Box::pin(
                self.store
                    .write_system_message_with_attachments(board, &caller, &thread, Some(key), action, ids),
            )
            .await
        };
        let receipt = match result {
            Ok(receipt) => receipt,
            Err(error)
                if error
                    .downcast_ref::<AccessError>()
                    .is_some_and(|e| matches!(e, AccessError::Denied))
                    || matches!(
                        error.downcast_ref::<crate::attachments::AttachmentError>(),
                        Some(crate::attachments::AttachmentError::Missing)
                    ) =>
            {
                return revoked().await;
            }
            Err(error) => return Err(error),
        };
        let view = self
            .append(
                board,
                id,
                &caller.actor(),
                ScheduleEvent::Delivered {
                    due_at_ms: due,
                    message_id: Some(receipt.message_id),
                },
            )
            .await?;
        self.arm(board, &view).await?;
        Ok(view)
    }
}

fn action(board: &str, id: &str, due: u64, spec: &ScheduleSpec) -> Result<(String, ThreadAction)> {
    let occurrence = occurrence_id(board, id, due).to_string().to_ascii_lowercase();
    Ok(match &spec.target {
        ScheduleTarget::Post { channel } => (
            format!("thr-{occurrence}"),
            ThreadAction::Post {
                channel: channel.as_str().into(),
                content: spec.content.clone(),
                labels: spec.labels.clone(),
            },
        ),
        ScheduleTarget::Reply { thread } => {
            thread_id(thread)?;
            (
                thread.clone(),
                ThreadAction::Reply {
                    no_sync: None,
                    reply_to: None,
                    id: format!("msg-{occurrence}"),
                    after: None,
                    content: spec.content.clone(),
                    labels: spec.labels.clone(),
                },
            )
        }
    })
}
