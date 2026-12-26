use std::collections::{BTreeMap, BTreeSet};

use board_domain::{
    board::{ChannelPath, ChannelPattern},
    filter::LabelFilter,
    thread::Message,
};
use board_runtime::{
    Store,
    access::{Caller, actor_profile_name},
    lookup::Lookups,
    thread_history::{TaskOrigin, TaskTimeline, TaskWorker, ThreadHistory},
};
use connectrpc::{ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};

use super::{
    Gateway, RpcResult, api, b, constants::DEFAULT_TASK_LIMIT, invalid, message_with_reactions, readable_channels,
    service_error, t, task_out, thread_reactions,
};

/// The number of tasks to return, from a request's `limit`.
pub(super) fn task_limit(requested: u32) -> RpcResult<usize> {
    match requested {
        0 => Ok(DEFAULT_TASK_LIMIT),
        1..=500 => Ok(requested as usize),
        _ => Err(invalid("limit exceeds 500")),
    }
}

/// The threads of a board that may hold a task the caller can read, all as of one moment.
pub(super) struct TaskScan<'a> {
    channels: Vec<&'a ChannelPath>,
    pub(super) now_ms: u64,
    head: u64,
    threads: BTreeSet<String>,
}

/// One task as the board stood when it was scanned.
pub(super) struct ScannedTask<'a> {
    thread: &'a str,
    channel: &'a str,
    pub(super) root: &'a Message,
    pub(super) task: &'a t::Task,
    pub(super) origin: &'a TaskOrigin,
    pub(super) timeline: &'a TaskTimeline,
    history: &'a ThreadHistory,
    /// The queue state at the scan's `now_ms`, which can differ from the stored one.
    pub(super) state: &'static str,
    pub(super) state_changed_at_ms: u64,
}

/// Only some gateways send a profile with a display name, so an actor without one goes by the profile in its id.
pub(super) fn board_actor(
    id: String,
    name: Option<String>,
    avatar: Option<String>,
    workload: Option<bool>,
) -> api::BoardActor {
    let name = name
        .filter(|name| !name.is_empty())
        .or_else(|| actor_profile_name(&id).map(str::to_owned));
    api::BoardActor {
        id,
        name,
        avatar,
        workload,
        ..Default::default()
    }
}

fn worker_out(worker: &TaskWorker) -> api::BoardActor {
    let profile = worker.profile.as_ref();
    board_actor(
        worker.id.clone(),
        profile.map(|profile| profile.name.clone()),
        profile.and_then(|profile| profile.avatar.clone()),
        worker.is_workload,
    )
}

impl ScannedTask<'_> {
    pub(super) fn thread(&self) -> &str {
        self.thread
    }

    /// The wire form of this task, as `actor` sees it.
    pub(super) fn entry(&self, actor: &str) -> RpcResult<api::TaskListEntry> {
        let mut task = task_out(self.thread, self.task)?;
        task.state = self.state.into();
        if self.state != "claimed" {
            task.lease = Default::default();
        }
        Ok(api::TaskListEntry {
            thread_id: self.thread.to_owned(),
            channel: self.channel.to_owned(),
            root: buffa::MessageField::some(message_with_reactions(
                self.root,
                Some(&thread_reactions(self.history.state.conversation(), &self.root.id)),
                actor,
            )?),
            task: buffa::MessageField::some(task),
            owner: self.origin.actor.clone(),
            created_at_ms: self.timeline.created_at_ms,
            started_at_ms: self.timeline.started_at_ms,
            state_changed_at_ms: self.state_changed_at_ms,
            worker: self.timeline.worker.as_ref().map(worker_out).into(),
            ..Default::default()
        })
    }
}

impl Gateway {
    pub(super) async fn open_task_scan<'a>(
        &self,
        board_id: &str,
        board: &'a b::Board,
        caller: &'a Caller,
        scope: &ChannelPattern,
        head: u64,
    ) -> RpcResult<TaskScan<'a>> {
        let channels: Vec<_> = readable_channels(board, &caller.access)
            .filter(|channel| scope.matches(channel))
            .collect();
        let threads = Lookups::open(&self.store)
            .await
            .map_err(service_error)?
            .thread_candidates(board_id, &channels)
            .await
            .map_err(service_error)?;
        Ok(TaskScan {
            channels,
            // Read after the head, so no event in the scan is newer than it.
            now_ms: u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
            head,
            threads,
        })
    }

    /// Calls `visit` with every task the caller can read, leaving out those whose root was deleted.
    pub(super) async fn scan_tasks(
        &self,
        board: &str,
        caller: &Caller,
        scan: &TaskScan<'_>,
        mut visit: impl FnMut(ScannedTask<'_>) -> RpcResult<()>,
    ) -> RpcResult<()> {
        for thread in &scan.threads {
            let history = match self
                .store
                .read_thread_history_through(board, caller, thread, scan.head)
                .await
                .map_err(service_error)
            {
                Ok(history) => history,
                Err(error) if matches!(error.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) => {
                    continue;
                }
                Err(error) => return Err(error),
            };
            let (Some(root), Some(task), Some(origin), Some(timeline), Some(channel)) = (
                history.state.root(),
                history.state.task(),
                history.task_origin.as_ref(),
                history.task_timeline.as_ref(),
                history.state.channel.as_deref(),
            ) else {
                continue;
            };
            let path: ChannelPath = channel.parse().map_err(invalid)?;
            if root.is_deleted() || !scan.channels.contains(&&path) {
                continue;
            }
            visit(ScannedTask {
                thread,
                channel,
                root,
                task,
                origin,
                timeline,
                history: &history,
                state: task.queue_state_at(scan.now_ms),
                state_changed_at_ms: timeline.state_changed_at_ms(scan.now_ms),
            })?;
        }
        Ok(())
    }

    pub(super) async fn handle_list_tasks(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListTasksRequest>,
    ) -> ServiceResult<api::ListTasksResponse> {
        let request = input.to_owned_message();
        let board = &request.board_id;
        let caller = self.caller(&ctx, board).await?;
        let requested_state = request.state.as_deref().unwrap_or("open");
        if !matches!(
            requested_state,
            "open" | "all" | "waiting" | "ready" | "claimed" | "blocked" | "completed" | "failed" | "canceled"
        ) {
            return Err(invalid("invalid task state"));
        }
        let limit = task_limit(request.limit)?;
        let scope = match request.channel.as_str() {
            "" => ChannelPattern::Everywhere,
            pattern => ChannelPattern::try_from(pattern.to_owned()).map_err(invalid)?,
        };
        let labels = request
            .label
            .iter()
            .map(|term| LabelFilter::parse_native(term))
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let after = request
            .after
            .as_deref()
            .map(|cursor| Store::thread_read_position(board, cursor))
            .transpose()
            .map_err(service_error)?
            .unwrap_or_default();

        let (board_state, head) =
            tokio::try_join!(self.store.board_state(board), self.store.thread_read_head()).map_err(service_error)?;
        let scan = self.open_task_scan(board, &board_state, &caller, &scope, head).await?;
        let actor = caller.actor();
        let assignee = request
            .assignee
            .as_deref()
            .map(|requested| if requested == "me" { actor.as_str() } else { requested });
        let mut selected = BTreeMap::new();
        self.scan_tasks(board, &caller, &scan, |found| {
            let position = found.origin.position;
            if position <= after
                || !matches_state(requested_state, found.state)
                || request.owner.as_deref().is_some_and(|owner| {
                    if owner == "me" {
                        !caller.authored_message(&found.origin.actor)
                    } else {
                        owner != found.origin.actor
                    }
                })
                || assignee.is_some_and(|assignee| found.task.assignee() != Some(assignee))
                || !labels
                    .iter()
                    .all(|label| label.matches_task(found.root, Some(found.state)))
            {
                return Ok(());
            }
            if selected.len() > limit && selected.last_key_value().is_some_and(|(last, _)| position >= *last) {
                return Ok(());
            }
            selected.insert(position, found.entry(&actor)?);
            if selected.len() > limit + 1 {
                selected.pop_last();
            }
            Ok(())
        })
        .await?;
        let next = if selected.len() > limit {
            selected.pop_last();
            selected
                .last_key_value()
                .map(|(position, _)| Store::thread_read_cursor(board, *position).0)
                .unwrap_or_default()
        } else {
            String::new()
        };
        Response::ok(api::ListTasksResponse {
            tasks: selected.into_values().collect(),
            next,
            ..Default::default()
        })
    }
}

fn matches_state(requested: &str, actual: &str) -> bool {
    match requested {
        "all" => true,
        "open" => matches!(actual, "waiting" | "ready" | "claimed" | "blocked"),
        state => state == actual,
    }
}
