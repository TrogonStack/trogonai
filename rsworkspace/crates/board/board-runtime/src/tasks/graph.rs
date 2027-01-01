use super::{GraphIntent, TaskQueue};
use crate::{Family, thread_revision::is_revision_conflict};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    task::{TaskCommand, TaskError, VercelTaskCommand},
    task_graph::{GraphError, TaskGraph, TaskGraphCommand},
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState, ThreadWrite},
};
use std::collections::BTreeSet;
use trogon_decider::{EventData, EventDecode, Events, Evolve};
use trogon_decider_nats::{TROGON_EVENT_TYPE, subject_current_position};
use trogon_decider_runtime::{CommandSuccess, ConflictRetryLimit, Headers, StreamPosition};
use trogonai_board_coordination_proto::tasks::v1::{self, __buffa::oneof::task_graph_event::Event};

fn graph_error(error: &anyhow::Error) -> Option<&GraphError> {
    error.chain().find_map(|cause| cause.downcast_ref::<GraphError>())
}

type ThreadResult = CommandSuccess<ThreadState, ThreadEvent>;

impl TaskQueue<'_> {
    async fn record_graph(&self, board: &str, event: impl Into<Event>) -> Result<()> {
        let adapter = self.store.aggregate(board, Family::TaskGraph)?;
        let snapshots = self.store.family_snapshot(board, Family::TaskGraph);
        let command = TaskGraphCommand(event.into());
        match snapshots
            .command(&adapter, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(super::constants::GRAPH_RETRIES)?)
            .with_headers(Headers::from_entries([("board", board)])?)
            .execute()
            .await
        {
            Ok(_) => Ok(()),
            Err(error) => {
                let error = anyhow::Error::from(error);
                if error
                    .chain()
                    .any(|c| c.downcast_ref::<GraphError>() == Some(&GraphError::AlreadyApplied))
                {
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }

    pub(super) async fn recover_graph(&self, board: &str) -> Result<()> {
        let state = self
            .store
            .state::<TaskGraph, v1::TaskGraphEvent>(board, Family::TaskGraph, "graph")
            .await?;
        for p in &state.as_ref().pending {
            self.finish_proposal(board, p).await?;
        }
        Ok(())
    }

    async fn finish_proposal(&self, board: &str, p: &v1::TaskNeedsProposed) -> Result<Option<ThreadResult>> {
        match self.apply_proposal(board, p).await {
            Err(error) if crate::ResolveError::is_deleted(&error) => {
                self.record_graph(
                    board,
                    v1::TaskNeedsAbandoned {
                        proposal: p.proposal.clone(),
                        reason: "deleted".into(),
                    },
                )
                .await?;
                Ok(None)
            }
            result => result,
        }
    }

    async fn apply_proposal(&self, board: &str, p: &v1::TaskNeedsProposed) -> Result<Option<ThreadResult>> {
        let command: ThreadCommand = serde_json::from_slice(&p.frozen_command)?;
        let expected = Some(StreamPosition::try_new(p.expected_position)?);
        let intent = GraphIntent { command, expected };
        let mut result = self.recovered_graph_result(board, &intent).await?;
        let mut reason = "revision_conflict";
        if result.is_none() {
            let seen = self.store.observe_thread(board, &p.task).await?;
            if seen.position == expected {
                match ThreadWrite::new(&intent.command, self.store.live_run_details)
                    .and_then(|write| seen.state.decide(&write))
                {
                    Ok(events) if !events.is_empty() => {
                        match self.store.append_thread(board, &intent.command, expected).await {
                            Ok(value) => result = Some(value),
                            Err(error) if is_revision_conflict(&error) => (),
                            Err(error) => {
                                result = self.recovered_graph_result(board, &intent).await?;
                                if result.is_none() {
                                    return Err(error);
                                }
                            }
                        }
                    }
                    _ => {
                        let close = ThreadCommand {
                            idempotency_key: Some(format!("board.graph.close.{}", p.proposal)),
                            action: ThreadAction::CloseGraphEffect {
                                proposal: p.proposal.clone(),
                            },
                            ..intent.command.clone()
                        };
                        if let Err(error) = self.store.append_thread(board, &close, expected).await
                            && !is_revision_conflict(&error)
                            && !error.chain().any(|cause| {
                                matches!(
                                    cause.downcast_ref::<ThreadError>(),
                                    Some(ThreadError::AlreadyApplied { .. })
                                )
                            })
                        {
                            return Err(error);
                        }
                        reason = "rejected";
                    }
                }
            }
            if result.is_none() {
                result = self.recovered_graph_result(board, &intent).await?;
            }
        }
        #[cfg(feature = "test-support")]
        ensure!(
            result.is_none() || self.interrupt_at != Some(super::TaskInterruption::AfterGraphThreadAppend),
            "interrupted after graph thread append"
        );
        if let Some(applied) = &result {
            self.record_graph(
                board,
                v1::TaskNeedsCommitted {
                    proposal: p.proposal.clone(),
                    thread_position: applied.stream_position.as_u64(),
                },
            )
            .await?;
        } else {
            ensure!(
                self.store.observe_thread(board, &p.task).await?.position != expected,
                "graph effect remains pending"
            );
            self.record_graph(
                board,
                v1::TaskNeedsAbandoned {
                    proposal: p.proposal.clone(),
                    reason: reason.into(),
                },
            )
            .await?;
        }
        Ok(result)
    }

    #[cfg(feature = "test-support")]
    pub async fn interruptible_graph_command(&self, board: &str, cmd: &ThreadCommand) -> Result<ThreadResult> {
        self.graph_command(board, cmd).await
    }

    pub(crate) async fn graph_command(&self, board: &str, input: &ThreadCommand) -> Result<ThreadResult> {
        let mut command = input.clone();
        let key = command
            .idempotency_key
            .get_or_insert_with(|| format!("board.graph.{}", ulid::Ulid::generate()))
            .clone();
        let mut conflicts = 0;
        while conflicts < super::constants::GRAPH_RETRIES {
            self.project_rows(board).await?;
            let seen = self.store.observe_thread(board, &command.thread_id).await?;
            let vercel = matches!(
                command.action,
                ThreadAction::VercelTask { .. } | ThreadAction::StartVercelTask { .. }
            );
            let (needs, now_ms, edit) = match &mut command.action {
                ThreadAction::CreateTask { needs, .. } => (needs.clone(), 0, false),
                ThreadAction::StartVercelTask { start, .. } => {
                    start.completed = self.satisfied(board, &start.needs).await?;
                    (start.needs.clone(), 0, false)
                }
                ThreadAction::Task {
                    command: TaskCommand::SetNeeds { needs, completed },
                    now_ms,
                }
                | ThreadAction::VercelTask {
                    command: VercelTaskCommand::SetNeeds { needs, completed },
                    now_ms,
                } => {
                    *completed = self.satisfied(board, needs).await?;
                    (needs.clone(), *now_ms, true)
                }
                _ => anyhow::bail!("expected dependency graph command"),
            };
            let write = ThreadWrite::new(&command, self.store.live_run_details)?;
            ensure!(!seen.state.decide(&write)?.is_empty(), ThreadError::NoChange);
            self.check_needs_rows(board, &command.thread_id, &needs, vercel).await?;
            if !edit {
                return self.store.append_thread(board, &command, seen.position).await;
            }
            let proposal = v1::TaskNeedsProposed {
                proposal: ulid::Ulid::generate().to_string(),
                task: command.thread_id.clone(),
                needs: needs.into_iter().collect(),
                actor: command.actor.clone(),
                key: key.clone(),
                expected_position: seen.position.context("missing task position")?.as_u64(),
                now_ms,
                frozen_command: serde_json::to_vec(&command)?,
            };
            match self.record_graph(board, proposal.clone()).await {
                Ok(()) => {
                    #[cfg(feature = "test-support")]
                    ensure!(
                        self.interrupt_at != Some(super::TaskInterruption::AfterProposal),
                        "interrupted after graph proposal"
                    );
                    if let Some(result) = self.finish_proposal(board, &proposal).await? {
                        return Ok(result);
                    }
                }
                Err(error) => match graph_error(&error) {
                    Some(GraphError::NotIndexed(ids)) => {
                        let mut registered = false;
                        for id in ids {
                            let source = self.store.observe_thread(board, id).await?;
                            let task = source.state.task().ok_or(TaskError::InvalidDependencies)?;
                            let register = v1::TaskRegistered {
                                task: id.clone(),
                                needs: task.needs().to_vec(),
                                thread_position: source.position.context("missing task position")?.as_u64(),
                            };
                            match self.record_graph(board, register).await {
                                Ok(()) => registered = true,
                                Err(error)
                                    if is_revision_conflict(&error)
                                        || graph_error(&error) == Some(&GraphError::Pending) => {}
                                Err(error) => return Err(error),
                            }
                        }
                        if registered {
                            continue;
                        }
                    }
                    Some(GraphError::Pending) => self.recover_graph(board).await?,
                    Some(GraphError::Cycle) => return Err(TaskError::InvalidDependencies.into()),
                    _ if is_revision_conflict(&error) => (),
                    _ => return Err(error),
                },
            }
            conflicts += 1;
        }
        anyhow::bail!("dependency proposal conflict retry limit exceeded")
    }

    async fn satisfied(&self, board: &str, needs: &BTreeSet<String>) -> Result<BTreeSet<String>> {
        let mut satisfied = BTreeSet::new();
        for need in needs {
            if self.completed_row(board, need).await? {
                satisfied.insert(need.clone());
            }
        }
        Ok(satisfied)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;

impl TaskQueue<'_> {
    async fn recovered_graph_result(&self, board: &str, intent: &GraphIntent) -> Result<Option<ThreadResult>> {
        let subject = self.subject(board, &intent.command.thread_id).await?;
        let Some(last) = subject_current_position(self.store.stream(), &subject).await? else {
            return Ok(None);
        };
        let mut from = 1;
        let mut state = ThreadState::default();
        let mut batch = Vec::new();
        let fingerprint = intent.command.fingerprint()?;
        let expected = intent.expected.map_or(0, |p| p.as_u64());
        loop {
            if from > last.as_u64() {
                return Ok(None);
            }
            let raw = match self
                .store
                .stream()
                .raw_message_builder()
                .sequence(from)
                .next_by_subject(subject.as_str())
                .send()
                .await
            {
                Ok(raw) => raw,
                Err(err) if err.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
                Err(err) => return Err(err.into()),
            };
            let kind = raw
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("missing graph event type")?
                .as_str();
            if crate::issues::deletion::is_issue_fence(kind) {
                from = raw
                    .sequence
                    .checked_add(1)
                    .context("exhausted transfer fence sequence")?;
                continue;
            }
            let event = ThreadEvent::decode(EventData::new(kind, &raw.payload))?.context("unknown graph event")?;
            if raw.sequence <= expected {
                state = state.evolve(&event)?;
            } else {
                let found = event.actor == intent.command.actor
                    && event.receipt().is_some_and(|r| {
                        Some(&r.key) == intent.command.idempotency_key.as_ref()
                            && r.fingerprint.as_slice() == fingerprint
                    });
                batch.push(event);
                if found {
                    return Ok(Some(CommandSuccess::recover(
                        state,
                        Events::from_vec(batch).context("missing graph command events")?,
                        StreamPosition::try_new(raw.sequence)?,
                    )?));
                }
                if batch.last().is_some_and(|e| e.receipt().is_some()) {
                    return Ok(None);
                }
            }
            from = raw.sequence.checked_add(1).context("exhausted stream sequence")?;
        }
    }
}
