use crate::{
    Family, Store,
    access::{AccessError, Caller, actor_id},
    board_id,
    reactors::{self, FaultPoint, ProcessManager, ReactorKind},
    thread_id, valid_schedule_id,
};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use board_domain::{
    board::{ChannelPath, ChannelPattern, GrantScope, Permission, Permissions},
    reactor::{Pending, ReactorDecideError, StepCommand, StepOutcome},
    schedule::{
        ScheduleCancellation, ScheduleCancellationReason, ScheduleCommand, ScheduleError, ScheduleEvent, ScheduleSpec,
        ScheduleState, ScheduleStatus, ScheduleTarget, ScheduleView, VercelSchedule,
    },
    thread::ThreadAction,
    watcher::Owner,
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, Headers, ReadFrom, ReadStreamRequest, StreamRead,
};
use trogon_scheduler_domain::{
    CreateSchedule,
    domain::{Delivery, MessageContent, Schedule, ScheduleEventStatus, ScheduleMessage},
};
use trogon_scheduler_domain::{RemoveSchedule, RemoveScheduleError};

#[derive(serde::Serialize)]
struct ScheduleTimerPayload<'a> {
    board: &'a str,
    schedule: &'a str,
    due_at_ms: u64,
}

#[derive(Clone)]
pub struct Schedules {
    store: Store,
    reactor: ProcessManager,
    timers: Arc<trogon_scheduler::Store>,
    repaired: Arc<tokio::sync::Mutex<u64>>,
    attempt_lease: Duration,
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

pub(crate) mod constants;
use constants::{ATTEMPT_LEASE, SCHEDULE_RETRIES, SCHEDULER_ACTOR, VERCEL_OCCURRENCE};

pub use crate::schedule_occurrence::ScheduleOccurrence;
pub(crate) use crate::schedule_occurrence::occurrence_header;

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
            reactor: ProcessManager::open(store, ReactorKind::Schedules).await?,
            repaired: Default::default(),
            timers: Arc::new(Box::pin(trogon_scheduler::connect_store(store.js.client())).await?),
            attempt_lease: ATTEMPT_LEASE,
        })
    }

    /// Sets how long a step that records a command may still be running it, so no other step
    /// settles it on the absence of its effect.
    pub fn with_attempt_lease(mut self, lease: Duration) -> Self {
        self.attempt_lease = lease;
        self
    }

    fn lease_until(&self, now: u64) -> u64 {
        now.saturating_add(u64::try_from(self.attempt_lease.as_millis()).unwrap_or(u64::MAX))
    }

    /// Repair the gap between a Board aggregate append and its native scheduler command.
    async fn repair_timers(&self) -> Result<()> {
        let mut last = self.repaired.lock().await;
        let start_sequence = last.checked_add(1).context("schedule projection exhausted")?;
        let consumer = self
            .store
            .stream()
            .create_consumer(pull::OrderedConfig {
                filter_subject: "trogonai.board.v1.events.*.schedule.*".into(),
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
            let mut subject = message.subject.as_str().split('.').skip(4);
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
            if !crate::valid_board_id(&target.board)
                || !valid_schedule_id(&target.schedule)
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
                _ if self.release(&target.board, &target.schedule, target.due_at_ms).await? => {
                    self.retire(&target.board, &target.schedule, target.due_at_ms).await?
                }
                // The lane still holds a command, so the timer stays and keeps the schedule
                // stepping until a step settles it.
                _ => {
                    let entry = (target.board, target.schedule);
                    if !due.contains(&entry) {
                        due.push(entry);
                    }
                }
            }
        }
        Ok(due)
    }

    /// Whether the timer of occurrence `due`, which the schedule moved past, may be retired.
    ///
    /// The timer is what brings a schedule back to a step, so it outlives any command the lane
    /// still holds for the schedule: a step that crashed after recording one is settled by a later
    /// tick once its lease lapses. Before the timer goes, the lane records the occurrence as
    /// skipped, so a step that read the schedule before it moved past cannot record a command for
    /// the occurrence after its timer is gone.
    async fn release(&self, board: &str, id: &str, due: u64) -> Result<bool> {
        let lane = self.reactor.lane(board, id).await?;
        if lane.pending.is_none()
            && lane
                .after
                .as_deref()
                .and_then(|step| step.parse::<u64>().ok())
                .is_some_and(|after| after >= due)
        {
            return Ok(true);
        }
        let skipped = self
            .reactor
            .settle(
                board,
                id,
                lane.after.as_deref(),
                &due.to_string(),
                StepOutcome::Skipped,
                None,
            )
            .await?;
        Ok(matches!(skipped, Ok(()) | Err(ReactorDecideError::Settled(_))))
    }

    pub(crate) async fn load(store: &Store, board: &str, id: &str) -> Result<ScheduleView> {
        ensure!(valid_schedule_id(id), "invalid schedule id");
        store
            .state::<ScheduleState, ScheduleEvent>(board, Family::Schedule, id)
            .await?
            .0
            .ok_or(ScheduleError::Missing.into())
    }

    async fn append(&self, board: &str, id: &str, actor: &str, event: ScheduleEvent) -> Result<ScheduleView> {
        let adapter = self.store.aggregate(board, Family::Schedule)?;
        let cmd = ScheduleCommand { id: id.into(), event };
        let execution = CommandExecution::new(&adapter, &cmd).with_headers(Headers::from_entries([("actor", actor)])?);
        Box::pin(execution.execute())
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
        let payload = serde_json::to_string(&ScheduleTimerPayload {
            board,
            schedule: &view.id,
            due_at_ms,
        })?;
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
            catchup_window: None,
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
        Box::pin(self.create_with_attachments(board, id, caller, spec, Vec::new())).await
    }

    pub async fn create_with_attachments(
        &self,
        board: &str,
        id: &str,
        caller: &Caller,
        spec: ScheduleSpec,
        attachment_ids: Vec<String>,
    ) -> Result<ScheduleView> {
        Box::pin(self.create_with_metadata(board, id, caller, spec, None, attachment_ids)).await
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
        Box::pin(self.create_with_metadata(board, id, caller, spec, Some(metadata), options.attachment_ids)).await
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
        ensure!(valid_schedule_id(id), "invalid schedule id");
        spec.validate()?;
        if let ScheduleTarget::Reply { thread } = &mut spec.target {
            *thread = Box::pin(self.store.resolve_thread_id(board, &caller.access, thread)).await?;
        }
        let channel = match &spec.target {
            ScheduleTarget::Post { channel } => channel.clone(),
            ScheduleTarget::Reply { thread } => self
                .store
                .read_thread(board, caller, thread)
                .await?
                .channel
                .as_deref()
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
            // A schedule persists only the attachment identity; delivery re-resolves the
            // rest from the current upload, so claim-only fields must not affect retries.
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
                .await?
                .into_iter()
                .map(|attachment| board_domain::thread::Attachment {
                    id: attachment.id,
                    name: attachment.name,
                    content_type: attachment.content_type,
                    size: attachment.size,
                    ..Default::default()
                })
                .collect();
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
                // Vercel exposes both spellings as sch_<suffix>. Reserve a legacy
                // schedule's wire ID even after cancellation.
                let suffix = id
                    .strip_prefix("sch_")
                    .ok_or(crate::InvalidRequest("new schedule IDs require sch_"))?;
                match Self::created_at(&self.store, board, &format!("sch-{suffix}")).await {
                    Ok(_) => return Err(crate::InvalidRequest("schedule id already exists").into()),
                    Err(e) if e.downcast_ref::<ScheduleError>() == Some(&ScheduleError::Missing) => {}
                    Err(e) => return Err(e),
                }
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
                    principal: Some(caller.access.principal.clone()),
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
        let prefix = format!("trogonai.board.v1.events.{board}.schedule.");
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
            ensure!(valid_schedule_id(id), "invalid schedule id");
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
    ///
    /// The schedule reactor records the command it decided for an occurrence before it runs it.
    /// A step that finds a recorded command runs that command again, and a recorded delivery
    /// whose message already landed only records the delivery, so a crash never turns a sent
    /// occurrence into a revocation.
    pub async fn step<A>(&self, board: &str, id: &str, authenticate: A) -> Result<ScheduleView>
    where
        A: AsyncFn(&Owner) -> Result<Option<Caller>>,
    {
        // The lane is read before the schedule, so the schedule is at least as new as the occurrence
        // of any command the lane records: a command for another occurrence is one the schedule
        // moved past, never one this step's view of the schedule has not caught up with.
        let lane = self.reactor.lane(board, id).await?;
        reactors::fault(board, FaultPoint::Read).await?;
        let now = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        let view = Self::load(&self.store, board, id).await?;
        let current = match view.status {
            ScheduleStatus::Pending { due_at_ms } | ScheduleStatus::Delivering { due_at_ms } => Some(due_at_ms),
            _ => None,
        };
        let recorded = match lane.pending {
            Some(pending) if current.is_some_and(|due| pending.step == due.to_string()) => Some(pending),
            Some(stale) => {
                // The schedule moved past this command's occurrence, possibly to a terminal status
                // after a crash. The schedule and the occurrence's thread show what took effect.
                Box::pin(self.reconcile(board, id, &view, &stale)).await?;
                None
            }
            None => None,
        };
        let due = match view.status {
            ScheduleStatus::Pending { due_at_ms } if due_at_ms > now => {
                self.arm(board, &view).await?;
                return Ok(view);
            }
            ScheduleStatus::Pending { due_at_ms } | ScheduleStatus::Delivering { due_at_ms } => due_at_ms,
            _ => return Ok(view),
        };
        let occurrence = Occurrence::new(board, id, due, &view)?;
        let after = if recorded.is_some() { None } else { lane.after.clone() };
        if recorded.is_none() && after.as_deref() == Some(occurrence.step.as_str()) {
            return Self::load(&self.store, board, id).await;
        }
        if let Some(pending) = &recorded
            && pending.command != StepCommand::DeliverOccurrence
        {
            return Box::pin(self.withdraw(&occurrence, pending.command, &Attempt::resumed(pending))).await;
        }
        if let Some(pending) = &recorded
            && let Some(message_id) = Box::pin(occurrence.landed(&self.store)).await?
        {
            return Box::pin(self.delivered(&occurrence, &view, &occurrence.actor, message_id, &pending.attempt)).await;
        }
        let (command, caller) = Box::pin(self.decide(board, &view, &occurrence.thread, now, authenticate)).await?;
        reactors::fault(board, FaultPoint::Observed).await?;
        // Every schedule command is idempotent on the occurrence key, so a step resumes a recorded
        // delivery under its attempt instead of taking it over.
        let attempt = match recorded {
            Some(pending) if command == StepCommand::DeliverOccurrence => Attempt::resumed(&pending),
            recorded => {
                let pending = schedule_pending(&occurrence, command, self.lease_until(now));
                let attempt = Attempt::issued(&pending);
                let replaces = recorded.as_ref().map(|recorded| recorded.attempt.as_str());
                match Box::pin(self.reactor.issue(board, id, after.as_deref(), pending, replaces, now)).await? {
                    Ok(()) => {
                        reactors::fault(board, FaultPoint::Issued).await?;
                        attempt
                    }
                    Err(ReactorDecideError::InFlight(other)) if other.step == occurrence.step => {
                        if other.command != StepCommand::DeliverOccurrence {
                            return Box::pin(self.withdraw(&occurrence, other.command, &Attempt::resumed(&other)))
                                .await;
                        }
                        if command != StepCommand::DeliverOccurrence {
                            // Another step delivers this occurrence. It records the outcome.
                            return Self::load(&self.store, board, id).await;
                        }
                        Attempt::resumed(&other)
                    }
                    Err(_) => return Self::load(&self.store, board, id).await,
                }
            }
        };
        Box::pin(self.run(&occurrence, &view, command, caller, &attempt)).await
    }

    /// Decides the command for a due occurrence from the owner's current access.
    async fn decide<A>(
        &self,
        board: &str,
        view: &ScheduleView,
        thread: &str,
        now: u64,
        authenticate: A,
    ) -> Result<(StepCommand, Option<Caller>)>
    where
        A: AsyncFn(&Owner) -> Result<Option<Caller>>,
    {
        const REVOKE: (StepCommand, Option<Caller>) = (StepCommand::RevokeOccurrence, None);
        if view.owner.delegated_until.is_some_and(|expiry| now / 1000 >= expiry) {
            return Ok(REVOKE);
        }
        let Some(mut caller) = authenticate(&view.owner).await? else {
            return Ok(REVOKE);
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
            return Ok(REVOKE);
        }
        if let Some(metadata) = &view.vercel {
            caller.profile_details.clone_from(&metadata.author_profile);
            if matches!(&view.spec.target, ScheduleTarget::Reply { .. }) {
                let target = self.store.thread_state(board, thread).await?;
                if scope.is_some() && target.channel.as_deref() != Some(view.channel.as_str()) {
                    return Ok(REVOKE);
                }
                if target.root().is_none_or(|message| message.is_deleted()) {
                    return Ok((StepCommand::CancelOccurrence, None));
                }
            }
        }
        Ok((StepCommand::DeliverOccurrence, Some(caller)))
    }

    /// Runs a recorded command and records its outcome. A delivery decided without a caller,
    /// because it resumes after a crash, authenticates again first.
    async fn run(
        &self,
        occurrence: &Occurrence,
        view: &ScheduleView,
        command: StepCommand,
        caller: Option<Caller>,
        attempt: &Attempt,
    ) -> Result<ScheduleView> {
        if command != StepCommand::DeliverOccurrence {
            return Box::pin(self.withdraw(occurrence, command, attempt)).await;
        }
        let Some(caller) = caller else {
            anyhow::bail!("a schedule delivery needs the owner's caller");
        };
        Box::pin(self.deliver(occurrence, view, caller, attempt)).await
    }

    /// Revokes or cancels an occurrence and records the outcome under `attempt`.
    async fn withdraw(&self, occurrence: &Occurrence, command: StepCommand, attempt: &Attempt) -> Result<ScheduleView> {
        let event = match command {
            StepCommand::RevokeOccurrence => ScheduleEvent::AccessRevoked,
            StepCommand::CancelOccurrence => ScheduleEvent::VercelCanceled(ScheduleCancellation {
                actor: SCHEDULER_ACTOR.into(),
                principal: None,
                workflow_repository_id: None,
                reason: ScheduleCancellationReason::ThreadDeleted,
            }),
            StepCommand::DeliverOccurrence | StepCommand::DeliverEvent | StepCommand::DeadLetterEvent => {
                anyhow::bail!("{command:?} does not withdraw a schedule occurrence")
            }
            StepCommand::ImportAttachment | StepCommand::RetryAttachment | StepCommand::AwaitAttachment => {
                anyhow::bail!("{command:?} does not withdraw a schedule occurrence")
            }
        };
        let applied = Box::pin(self.apply(occurrence, SCHEDULER_ACTOR, event)).await?;
        reactors::fault(&occurrence.board, FaultPoint::Ran).await?;
        match applied {
            Applied::Taken(view) => {
                Box::pin(self.settle(occurrence, &occurrence.step, implied(command), &attempt.id)).await?;
                Ok(view)
            }
            Applied::Refused(view) => {
                Box::pin(self.settle_refused(occurrence, &view, command, attempt)).await?;
                Ok(view)
            }
        }
    }

    /// Settles a recorded command whose occurrence the schedule moved past.
    async fn reconcile(&self, board: &str, id: &str, view: &ScheduleView, pending: &Pending) -> Result<()> {
        let due = pending.step.parse().context("invalid schedule step")?;
        let occurrence = Occurrence::new(board, id, due, view)?;
        Box::pin(self.settle_refused(&occurrence, view, pending.command, &Attempt::resumed(pending))).await
    }

    /// Settles a command the schedule no longer takes with the outcome the schedule and the
    /// occurrence's thread show. A command whose effect is absent settles as skipped only under
    /// an attempt no other step may still be running: a step running it may yet post.
    async fn settle_refused(
        &self,
        occurrence: &Occurrence,
        view: &ScheduleView,
        command: StepCommand,
        attempt: &Attempt,
    ) -> Result<()> {
        let outcome = Box::pin(self.evidence(occurrence, view, command)).await?;
        if outcome == StepOutcome::Skipped && attempt.held_elsewhere()? {
            return Ok(());
        }
        Box::pin(self.settle(occurrence, &occurrence.step, outcome, &attempt.id)).await
    }

    /// The outcome `command` had on `occurrence`, read from the schedule and the occurrence's
    /// thread. Only a landed message is a delivery; a command whose effect is absent was skipped.
    async fn evidence(
        &self,
        occurrence: &Occurrence,
        view: &ScheduleView,
        command: StepCommand,
    ) -> Result<StepOutcome> {
        Ok(match command {
            StepCommand::RevokeOccurrence if view.status == ScheduleStatus::AccessRevoked => StepOutcome::Revoked,
            StepCommand::CancelOccurrence if view.status == ScheduleStatus::Canceled => StepOutcome::Canceled,
            StepCommand::DeliverOccurrence if Box::pin(occurrence.landed(&self.store)).await?.is_some() => {
                StepOutcome::Delivered
            }
            _ => StepOutcome::Skipped,
        })
    }

    async fn deliver(
        &self,
        occurrence: &Occurrence,
        view: &ScheduleView,
        caller: Caller,
        attempt: &Attempt,
    ) -> Result<ScheduleView> {
        let board = occurrence.board.as_str();
        if matches!(view.status, ScheduleStatus::Pending { .. })
            && let Applied::Refused(view) = Box::pin(self.apply(
                occurrence,
                &caller.actor(),
                ScheduleEvent::Started {
                    due_at_ms: occurrence.due,
                },
            ))
            .await?
        {
            if view.status
                == (ScheduleStatus::Delivering {
                    due_at_ms: occurrence.due,
                })
            {
                // Another step started the occurrence and posts it; the step stays pending for it.
                return Ok(view);
            }
            // The schedule moved past the occurrence before it started, so nothing is posted.
            Box::pin(self.settle_refused(occurrence, &view, StepCommand::DeliverOccurrence, attempt)).await?;
            return Ok(view);
        }
        reactors::fault(board, FaultPoint::Began).await?;
        let (thread, mut action) = action(board, &occurrence.id, occurrence.due, &view.spec)?;
        let scope = view.vercel.as_ref().and_then(|metadata| metadata.scope.as_ref());
        let attachments = match &mut action {
            ThreadAction::Post { content, .. } | ThreadAction::Reply { content, .. } => {
                std::mem::take(&mut content.attachments)
            }
            _ => Vec::new(),
        };
        let ids: Vec<_> = attachments.into_iter().map(|attachment| attachment.id).collect();
        let key = occurrence.key.clone();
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
                let now = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
                let revoke = schedule_pending(occurrence, StepCommand::RevokeOccurrence, self.lease_until(now));
                let revoked = Attempt::issued(&revoke);
                return match Box::pin(
                    self.reactor
                        .issue(board, &occurrence.id, None, revoke, Some(&attempt.id), now),
                )
                .await?
                {
                    Ok(()) => Box::pin(self.withdraw(occurrence, StepCommand::RevokeOccurrence, &revoked)).await,
                    Err(ReactorDecideError::InFlight(other))
                        if other.step == occurrence.step && other.command != StepCommand::DeliverOccurrence =>
                    {
                        Box::pin(self.withdraw(occurrence, other.command, &Attempt::resumed(&other))).await
                    }
                    Err(_) => Self::load(&self.store, board, &occurrence.id).await,
                };
            }
            Err(error) => return Err(error),
        };
        reactors::fault(board, FaultPoint::Ran).await?;
        Box::pin(self.delivered(occurrence, view, &caller.actor(), receipt.message_id, &attempt.id)).await
    }

    /// Records a landed occurrence on the schedule and settles it in the reactor.
    async fn delivered(
        &self,
        occurrence: &Occurrence,
        view: &ScheduleView,
        actor: &str,
        message_id: String,
        attempt: &str,
    ) -> Result<ScheduleView> {
        if matches!(view.status, ScheduleStatus::Pending { .. }) {
            self.apply(
                occurrence,
                actor,
                ScheduleEvent::Started {
                    due_at_ms: occurrence.due,
                },
            )
            .await?;
        }
        // The landed message is the delivery, whether or not the schedule still takes it.
        let view = self
            .apply(
                occurrence,
                actor,
                ScheduleEvent::Delivered {
                    due_at_ms: occurrence.due,
                    message_id: Some(message_id),
                },
            )
            .await?
            .view();
        self.settle(occurrence, &occurrence.step, StepOutcome::Delivered, attempt)
            .await?;
        self.arm(&occurrence.board, &view).await?;
        Ok(view)
    }

    /// Appends a reactor command's schedule event once. A schedule that already moved past the
    /// occurrence refuses it and returns its current view.
    async fn apply(&self, occurrence: &Occurrence, actor: &str, event: ScheduleEvent) -> Result<Applied> {
        let board = occurrence.board.as_str();
        let id = occurrence.id.as_str();
        let adapter = self.store.aggregate(board, Family::Schedule)?;
        let cmd = ScheduleCommand { id: id.into(), event };
        let result = Box::pin(
            CommandExecution::new(&adapter, &cmd)
                .with_headers(Headers::from_entries([("actor", actor)])?)
                .with_conflict_retry(ConflictRetryLimit::try_new(SCHEDULE_RETRIES)?)
                .execute(),
        )
        .await;
        match result {
            Ok(written) => Ok(Applied::Taken(written.state.0.context("missing schedule after write")?)),
            Err(CommandError::Decide(ScheduleError::Inactive)) => {
                Ok(Applied::Refused(Self::load(&self.store, board, id).await?))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Settles `step` under the attempt that holds it. A step another attempt took over is left
    /// to that attempt.
    async fn settle(&self, occurrence: &Occurrence, step: &str, outcome: StepOutcome, attempt: &str) -> Result<()> {
        match self
            .reactor
            .settle(&occurrence.board, &occurrence.id, None, step, outcome, Some(attempt))
            .await?
        {
            Ok(()) | Err(ReactorDecideError::Settled(_) | ReactorDecideError::InFlight(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// What appending a schedule event did, with the schedule's view afterwards.
enum Applied {
    Taken(ScheduleView),
    Refused(ScheduleView),
}

impl Applied {
    fn view(self) -> ScheduleView {
        match self {
            Self::Taken(view) | Self::Refused(view) => view,
        }
    }
}

/// A schedule command for `occurrence` under a fresh attempt. Each schedule command is
/// idempotent on the occurrence key, so a resuming step runs it again under the same attempt
/// instead of taking it over. The lease only bounds how long the issuing step may still be
/// running it.
fn schedule_pending(occurrence: &Occurrence, command: StepCommand, lease_until_ms: u64) -> Pending {
    Pending {
        step: occurrence.step.clone(),
        command,
        command_id: occurrence.key.clone(),
        failures: 0,
        attempt: ulid::Ulid::generate().to_string(),
        lease_until_ms,
        retry_floor: None,
    }
}

/// The attempt a step runs a schedule command under.
struct Attempt {
    id: String,
    /// Until when the step that issued the attempt may still be running it. Zero when this step
    /// issued it.
    elsewhere_until_ms: u64,
}

impl Attempt {
    /// An attempt this step recorded.
    fn issued(pending: &Pending) -> Self {
        Self {
            id: pending.attempt.clone(),
            elsewhere_until_ms: 0,
        }
    }

    /// An attempt another step recorded, which this step runs again.
    fn resumed(pending: &Pending) -> Self {
        Self {
            elsewhere_until_ms: pending.lease_until_ms,
            ..Self::issued(pending)
        }
    }

    /// Whether the step that issued the attempt may still be running it.
    fn held_elsewhere(&self) -> Result<bool> {
        let now = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        Ok(now < self.elsewhere_until_ms)
    }
}

/// The outcome a recorded schedule command settles with once the schedule took it.
fn implied(command: StepCommand) -> StepOutcome {
    match command {
        StepCommand::RevokeOccurrence => StepOutcome::Revoked,
        StepCommand::CancelOccurrence => StepOutcome::Canceled,
        StepCommand::DeliverOccurrence | StepCommand::DeliverEvent | StepCommand::DeadLetterEvent => {
            StepOutcome::Delivered
        }
        StepCommand::ImportAttachment | StepCommand::RetryAttachment | StepCommand::AwaitAttachment => {
            StepOutcome::Skipped
        }
    }
}

/// One due occurrence of a schedule, as the reactor's lane step.
struct Occurrence {
    board: String,
    id: String,
    due: u64,
    step: String,
    /// The idempotency key the occurrence's message carries.
    key: String,
    thread: String,
    /// The schedule owner, who authors the occurrence's message.
    actor: String,
}

impl Occurrence {
    fn new(board: &str, id: &str, due: u64, view: &ScheduleView) -> Result<Self> {
        let (thread, _) = action(board, id, due, &view.spec)?;
        let key = if view.vercel.is_some() {
            format!("{VERCEL_OCCURRENCE}{id}.{due}")
        } else {
            format!("board.schedule.{id}.{due}")
        };
        Ok(Self {
            board: board.to_owned(),
            id: id.to_owned(),
            due,
            step: due.to_string(),
            key,
            thread,
            actor: actor_id(&view.owner.principal, view.owner.profile.as_deref()),
        })
    }

    /// The message id of the occurrence when its keyed message already landed.
    async fn landed(&self, store: &Store) -> Result<Option<String>> {
        Ok(store
            .thread_state(&self.board, &self.thread)
            .await?
            .receipt_message_id(&self.actor, &self.key)
            .map(str::to_owned))
    }
}

fn action(board: &str, id: &str, due: u64, spec: &ScheduleSpec) -> Result<(String, ThreadAction)> {
    // A resumed occurrence must reproduce the IDs derived before the cutover.
    let separator = if id.starts_with("sch-") { '-' } else { '_' };
    let occurrence = occurrence_id(board, id, due).to_string().to_ascii_lowercase();
    Ok(match &spec.target {
        ScheduleTarget::Post { channel } => (
            format!("thr{separator}{occurrence}"),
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
                    id: format!("msg{separator}{occurrence}"),
                    after: None,
                    content: spec.content.clone(),
                    labels: spec.labels.clone(),
                },
            )
        }
    })
}

#[cfg(test)]
mod tests;
