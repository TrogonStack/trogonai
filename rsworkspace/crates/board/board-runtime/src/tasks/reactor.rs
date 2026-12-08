use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    task::TaskCommand,
    task_reactor::{React, StaleReactionError, TaskReactor},
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent},
};
use sha2::{Digest, Sha256};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::{CommandId, Headers, StreamPosition};
use trogonai_proto::board::tasks::v1::{
    __buffa::oneof::task_reactor_event::Event, ReactionCheckpoint, ReactionPlanned, ReactionSettled, ReactionTarget,
    ReactorCursorImported, TaskReactorEvent,
};

use super::{TaskQueue, clock_ms};
use crate::{Family, thread_revision::is_revision_conflict};

pub(super) fn target_order(target: &ReactionTarget) -> (bool, bool, &str, &str, &str) {
    (
        target.kind == "dependency",
        target.kind != "outputs",
        &target.thread,
        &target.kind,
        &target.dependency,
    )
}

impl TaskQueue<'_> {
    pub(super) async fn tick_rows(&self, board: &str) -> Result<()> {
        let high = self.project_rows(board).await?;
        self.run_reactor(board, high).await?;
        self.project_rows(board).await?;
        Ok(())
    }

    async fn next_reaction(
        &self,
        board: &str,
        start: u64,
        high: u64,
        resume_after: Option<&ReactionTarget>,
    ) -> Result<Option<Event>> {
        let mut cursor = start;
        while cursor < high {
            let raw = match self
                .store
                .stream()
                .raw_message_builder()
                .sequence(cursor.checked_add(1).context("exhausted sequence")?)
                .next_by_subject("trogonai.board.v1.events.*.thread.*")
                .send()
                .await
            {
                Ok(raw) if raw.sequence <= high => raw,
                Ok(_) => break,
                Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(e) => return Err(e.into()),
            };
            cursor = raw.sequence;
            let (home, id) = raw
                .subject
                .as_str()
                .strip_prefix("trogonai.board.v1.events.")
                .and_then(|s| s.split_once(".thread."))
                .context("invalid thread subject")?;
            let kind = raw
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("missing event type")?
                .as_str();
            let owner = raw.headers.get("Trogon-Header-board").map_or(home, |v| v.as_str());
            if owner != board || crate::issues::deletion::is_issue_fence(kind) {
                continue;
            }
            let event = ThreadEvent::decode(EventData::new(kind, &raw.payload))?
                .into_decoded()
                .context("invalid thread event")?;
            ensure!(event.thread_id == id, "wrong task event id");
            let after = resume_after.filter(|_| cursor == start + 1);
            let targets = self.reaction_targets(board, &event, after).await?;
            if targets.is_empty() {
                continue;
            }
            let mut plan = ReactionPlanned {
                source_subject: raw.subject.to_string(),
                source_sequence: cursor,
                now_ms: Some(clock_ms()?),
                ..Default::default()
            };
            // Leave room for JetStream headers and the continuation flag.
            let mut budget = self
                .store
                .js
                .client()
                .server_info()
                .max_payload
                .saturating_sub(1024 + buffa::Message::encoded_len(&plan) as usize);
            for target in targets {
                // One field tag and up to five bytes for the protobuf length prefix.
                let bytes = buffa::Message::encoded_len(&target) as usize + 6;
                if plan.targets.len() == super::constants::REACTION_PAGE_TARGETS || bytes > budget {
                    ensure!(!plan.targets.is_empty(), "reaction target exceeds broker payload limit");
                    plan.has_more_targets = Some(true);
                    break;
                }
                budget -= bytes;
                plan.targets.push(target);
            }
            return Ok(Some(plan.into()));
        }
        if cursor > start {
            return Ok(Some(
                ReactionCheckpoint {
                    source_sequence: cursor,
                }
                .into(),
            ));
        }
        self.project_rows(board).await?;
        Ok(self.due_plan(board, clock_ms()?).await?.map(Into::into))
    }

    async fn reaction_transition(&self, board: &str, position: u64, event: impl Into<Event>) -> Result<()> {
        let adapter = self.store.aggregate(board, Family::TaskReactor)?;
        let snapshots = self.store.family_snapshot(board, Family::TaskReactor);
        let command = React(event.into());
        let expected = if position == 0 {
            None
        } else {
            Some(StreamPosition::try_new(position)?)
        };
        if let Err(error) = snapshots
            .command(&adapter, &command)
            .with_expected_revision(expected)
            .with_headers(Headers::from_entries([("board", board)])?)
            .execute()
            .await
        {
            let error = anyhow::Error::from(error);
            if !is_revision_conflict(&error) && !error.chain().any(|c| c.is::<StaleReactionError>()) {
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) async fn run_reactor(&self, board: &str, high: u64) -> Result<()> {
        loop {
            let (state, position) = self
                .store
                .state_at::<TaskReactor, TaskReactorEvent>(board, Family::TaskReactor, "reactor")
                .await?;
            if position == 0 {
                let (_, cursor) = super::load::<u64>(&self.needs, &format!("v2.reactor.{board}")).await?;
                self.reaction_transition(
                    board,
                    position,
                    ReactorCursorImported {
                        source_sequence: cursor.unwrap_or_default(),
                    },
                )
                .await?;
                continue;
            }
            if let Some(plan) = state.0.pending.as_option() {
                for target in &plan.targets {
                    self.run_target(board, position, plan, target).await?;
                }
                #[cfg(feature = "test-support")]
                ensure!(
                    self.interrupt_at != Some(super::TaskInterruption::BeforeReactionSettle),
                    "interrupted before reaction settle"
                );
                self.reaction_transition(
                    board,
                    position,
                    ReactionSettled {
                        source_sequence: plan.source_sequence,
                    },
                )
                .await?;
            } else if let Some(plan) = self
                .next_reaction(board, state.0.settled, high, state.0.resume_after.as_option())
                .await?
            {
                #[cfg(feature = "test-support")]
                let timer = matches!(&plan,Event::Planned(p) if p.timer==Some(true));
                self.reaction_transition(board, position, plan).await?;
                #[cfg(feature = "test-support")]
                ensure!(
                    !timer || self.interrupt_at != Some(super::TaskInterruption::AfterExpiryPlan),
                    "interrupted after expiry plan"
                );
            } else {
                return Ok(());
            }
        }
    }

    async fn run_target(
        &self,
        board: &str,
        plan_position: u64,
        plan: &ReactionPlanned,
        target: &ReactionTarget,
    ) -> Result<()> {
        let command = match target.kind.as_str() {
            "dependency" => TaskCommand::DependencyChanged {
                dependency: target.dependency.clone(),
                completed: target.completed,
                observed_position: target.observed_position,
            },
            "expire" => TaskCommand::Expire { epoch: target.epoch },
            "outputs" | "issue_work" | "output_work" => {
                let raw = self
                    .store
                    .stream()
                    .raw_message_builder()
                    .sequence(plan.source_sequence)
                    .send()
                    .await?;
                ensure!(raw.subject.as_str() == plan.source_subject, "wrong reaction source");
                let kind = raw
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .context("missing event type")?
                    .as_str();
                let event = ThreadEvent::decode(EventData::new(kind, &raw.payload))?
                    .into_decoded()
                    .context("missing reaction source")?;
                if target.kind == "outputs" {
                    self.store.materialize_output_records(board, &event).await?;
                } else if target.kind == "output_work" {
                    self.store.reconcile_output_work(board, &event).await?;
                } else {
                    self.store
                        .reconcile_task_work(board, &target.thread, &event.actor)
                        .await?;
                }
                return Ok(());
            }
            _ => anyhow::bail!("unknown reaction target"),
        };
        let mut digest = Sha256::new();
        let source = plan.source_sequence.to_string();
        let epoch = target.epoch.to_string();
        let components = if target.kind == "expire" {
            vec!["task-expire.v1", board, &target.thread, &epoch]
        } else {
            vec![
                "task-reaction.v1",
                &plan.source_subject,
                &source,
                &target.thread,
                &target.kind,
                &target.dependency,
            ]
        };
        for part in components {
            digest.update(u32::try_from(part.len())?.to_be_bytes());
            digest.update(part.as_bytes());
        }
        let key = hex::encode(digest.finalize());
        let command_id: CommandId = key[..32].parse()?;
        let command = ThreadCommand {
            actor_profile: None,
            actor_is_workload: false,
            can_write_locked: true,
            thread_id: target.thread.clone(),
            actor: "board.reactor".into(),
            idempotency_key: None,
            action: ThreadAction::Task {
                command,
                now_ms: plan.now_ms.context("missing reaction time")?,
            },
        };
        // Observe the receiver before checking ownership of the plan. A worker delayed
        // after this check can append only at the head it already observed.
        let seen = match self.store.observe_thread(board, &target.thread).await {
            Err(error) if crate::ResolveError::is_deleted(&error) => return Ok(()),
            result => result?,
        };
        let Some(head) = seen.position else {
            return Ok(());
        };
        let (_, active) = self
            .store
            .state_at::<TaskReactor, TaskReactorEvent>(board, Family::TaskReactor, "reactor")
            .await?;
        if active != plan_position {
            return Ok(());
        }
        if target.kind == "dependency"
            && seen.state.task().is_none_or(|task| {
                !task.needs().contains(&target.dependency)
                    || task.status().is_completed()
                    || task
                        .observed_positions
                        .get(&target.dependency)
                        .is_some_and(|pos| *pos >= target.observed_position)
            })
        {
            return Ok(());
        }
        let adapter = self.store.aggregate(board, Family::Thread)?;
        let snapshots = self.store.snapshot(board);
        if let Err(error) = snapshots
            .command(&adapter, &command)
            .with_expected_revision(head)
            .with_command_id(command_id)
            .with_headers(Headers::from_entries([("board", board)])?)
            .execute()
            .await
        {
            let error = anyhow::Error::from(error);
            match self.store.thread_state(board, &target.thread).await?.decide(&command) {
                Ok(events) if events.is_empty() => (),
                Err(
                    ThreadError::AlreadyApplied { .. }
                    | ThreadError::NoChange
                    | ThreadError::Deleted
                    | ThreadError::NoThread,
                ) => (),
                _ => return Err(error),
            }
        }
        Ok(())
    }
}
