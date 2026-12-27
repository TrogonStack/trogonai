use std::{cmp::Reverse, collections::BTreeMap};

use board_domain::{board::ChannelPattern, insights::median};
use board_runtime::{AvailableAgent, access::pending_permission};
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};

use super::{
    Gateway, RpcResult, api, can_read, invalid, service_error,
    task_lists::{ScannedTask, board_actor, task_limit},
};

/// One group of tasks. It counts every match and keeps only the newest `limit` of them.
struct Group {
    limit: usize,
    total: u64,
    newest: BTreeMap<(Reverse<u64>, String), api::TaskListEntry>,
}

impl Group {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            total: 0,
            newest: BTreeMap::new(),
        }
    }

    fn add(&mut self, found: &ScannedTask<'_>, actor: &str) -> RpcResult<()> {
        self.total += 1;
        let key = (Reverse(found.state_changed_at_ms), found.thread().to_owned());
        if self.newest.len() == self.limit && self.newest.last_key_value().is_some_and(|(last, _)| key > *last) {
            return Ok(());
        }
        self.newest.insert(key, found.entry(actor)?);
        if self.newest.len() > self.limit {
            self.newest.pop_last();
        }
        Ok(())
    }

    fn out(self) -> api::TaskGroup {
        api::TaskGroup {
            tasks: self.newest.into_values().collect(),
            total: self.total,
            ..Default::default()
        }
    }
}

/// `as_of_ms` caps the time, because a poll can land while the response is being put together.
fn available_out(agent: AvailableAgent, as_of_ms: u64) -> api::AvailableAgent {
    api::AvailableAgent {
        actor: buffa::MessageField::some(board_actor(
            agent.actor,
            agent.name,
            agent.avatar,
            Some(agent.is_workload),
        )),
        channel: agent.channel,
        labels: agent.labels.into_iter().collect(),
        seen_at_ms: agent.seen_at_ms.min(as_of_ms),
        ..Default::default()
    }
}

impl Gateway {
    pub(super) async fn handle_get_board_agents(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetBoardAgentsRequest>,
    ) -> ServiceResult<api::BoardAgents> {
        let request = input.to_owned_message();
        let board = &request.board_id;
        let caller = self.caller(&ctx, board).await?;
        if request.done_since_ms == 0 {
            return Err(invalid(
                "doneSinceMs is required: the start of the done range, in milliseconds since the Unix epoch",
            ));
        }
        let limit = task_limit(request.limit)?;

        let (board_state, head) =
            tokio::try_join!(self.store.board_state(board), self.store.thread_read_head()).map_err(service_error)?;
        let scan = self
            .open_task_scan(board, &board_state, &caller, &ChannelPattern::Everywhere, head)
            .await?;
        let as_of_ms = scan.now_ms;
        let available = self
            .store
            .available_agents(
                board,
                |channel| can_read(&board_state, &caller.access, channel),
                as_of_ms,
            )
            .await
            .map_err(service_error)?;

        let actor = caller.actor();
        let mut working = Group::new(limit);
        let mut attention = Group::new(limit);
        let mut done = Group::new(limit);
        let mut queued_total = 0;
        let mut turnarounds = Vec::new();
        self.scan_tasks(board, &caller, &scan, |found| {
            match found.state {
                "waiting" | "ready" => queued_total += 1,
                "claimed" if pending_permission(found.task, as_of_ms).is_none() => working.add(&found, &actor)?,
                "claimed" | "blocked" | "failed" => attention.add(&found, &actor)?,
                "completed" if found.state_changed_at_ms >= request.done_since_ms => {
                    done.add(&found, &actor)?;
                    turnarounds.extend(
                        found
                            .timeline
                            .started_at_ms
                            .and_then(|started| found.state_changed_at_ms.checked_sub(started)),
                    );
                }
                _ => {}
            }
            Ok(())
        })
        .await?;

        Response::ok(api::BoardAgents {
            board_id: board.clone(),
            as_of_ms,
            available: available
                .into_iter()
                .map(|agent| available_out(agent, as_of_ms))
                .collect(),
            working: working.out().into(),
            attention: attention.out().into(),
            done: done.out().into(),
            queued_total,
            median_turnaround_ms: median(turnarounds),
            ..Default::default()
        })
    }
}
