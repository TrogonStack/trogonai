use std::collections::BTreeMap;

use board_domain::{
    board::{ChannelPath, ChannelPattern, Permission},
    filter::LabelFilter,
};
use board_runtime::{Store, lookup::Lookups};
use connectrpc::{ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};

use super::{Gateway, api, invalid, message_with_reactions, service_error, task_out, thread_reactions};

impl Gateway {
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
        let limit = match request.limit {
            0 => 50,
            1..=500 => request.limit as usize,
            _ => return Err(invalid("limit exceeds 500")),
        };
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
        let channels: Vec<_> = board_state
            .channels()
            .iter()
            .filter(|channel| {
                scope.matches(channel)
                    && board_state
                        .resolve(&caller.access, channel)
                        .permissions
                        .contains(&Permission::Read)
            })
            .collect();
        let candidates = Lookups::open(&self.store)
            .await
            .map_err(service_error)?
            .thread_candidates(board, &channels)
            .await
            .map_err(service_error)?;
        let actor = caller.actor();
        let assignee = request
            .assignee
            .as_deref()
            .map(|requested| if requested == "me" { actor.as_str() } else { requested });
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        let mut selected = BTreeMap::new();
        for thread in candidates {
            let history = match self
                .store
                .read_thread_history_through(board, &caller, &thread, head)
                .await
                .map_err(service_error)
            {
                Ok(history) => history,
                Err(error) if matches!(error.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) => {
                    continue;
                }
                Err(error) => return Err(error),
            };
            let (Some(root), Some(task), Some(origin), Some(channel)) = (
                history.state.root(),
                history.state.task(),
                history.task_origin.as_ref(),
                history.state.channel.as_deref(),
            ) else {
                continue;
            };
            let path: ChannelPath = channel.parse().map_err(invalid)?;
            let state = task.queue_state_at(now_ms);
            if root.is_deleted()
                || !channels.contains(&&path)
                || origin.position <= after
                || !matches_state(requested_state, state)
                || request.owner.as_deref().is_some_and(|owner| {
                    if owner == "me" {
                        !caller.authored_message(&origin.actor)
                    } else {
                        owner != origin.actor
                    }
                })
                || assignee.is_some_and(|assignee| task.assignee() != Some(assignee))
                || !labels.iter().all(|label| label.matches_task(root, Some(state)))
            {
                continue;
            }
            if selected.len() > limit
                && selected
                    .last_key_value()
                    .is_some_and(|(last, _)| origin.position >= *last)
            {
                continue;
            }
            let mut projected_task = task_out(&thread, task)?;
            projected_task.state = state.into();
            if state != "claimed" {
                projected_task.lease = Default::default();
            }
            selected.insert(
                origin.position,
                api::TaskListEntry {
                    thread_id: thread,
                    channel: channel.to_owned(),
                    root: buffa::MessageField::some(message_with_reactions(
                        root,
                        Some(&thread_reactions(history.state.conversation(), &root.id)),
                        &actor,
                    )?),
                    task: buffa::MessageField::some(projected_task),
                    owner: origin.actor.clone(),
                    ..Default::default()
                },
            );
            if selected.len() > limit + 1 {
                selected.pop_last();
            }
        }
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
