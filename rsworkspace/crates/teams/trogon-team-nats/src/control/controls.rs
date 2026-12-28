use std::num::NonZeroU32;

use async_nats::jetstream;
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, CommandId, CommandPrincipal, Evolve, PrincipalId, PrincipalKind,
    ReadFrom, ReadStreamRequest, ReplayLimit, StreamAppend, read_stream_for_execution,
};

use super::ControlError;
use super::aggregate::ControlAggregate;
use super::config::ControlStoreConfig;
use super::constants::{COMMAND_NAMESPACE, HISTORY_PAGE, LIMIT};
use super::decider::{DecideControl, DecideControlError, already_applied};
use super::event::ControlEvent;
use super::store::ControlJetStreamStore;
use super::stream_id::ControlStreamId;
use super::types::{ControlCommand, ControlDecision, ControlHistoryPage, ControlState};

/// Durable, tenant-scoped operator controls for peer handoffs.
#[derive(Clone)]
pub struct HandoffControls {
    store: ControlJetStreamStore,
}

impl HandoffControls {
    /// Opens (or validates) the protected control history for `tenant`.
    pub async fn open(js: jetstream::Context, tenant: &str, max_bytes: NonZeroU32) -> Result<Self, ControlError> {
        let config = ControlStoreConfig::new(tenant, max_bytes)?;
        Ok(Self {
            store: ControlJetStreamStore::open(js, &config).await?,
        })
    }

    /// Replays protected history for one handoff. Untouched handoffs are active at revision 1.
    pub async fn read(&self, project: &str, team: &str, handoff: &str) -> Result<ControlState, ControlError> {
        let stream = ControlStreamId::new(project, team, handoff)?;
        Ok(self.load(&stream).await?.view())
    }

    /// Returns a validated newest-first page (max 20) of operator decisions.
    ///
    /// `before_revision` is exclusive; `None` starts at the latest decision. When earlier
    /// decisions remain, `next_before_revision` is the oldest revision in this page; otherwise `0`.
    pub async fn history(
        &self,
        project: &str,
        team: &str,
        handoff: &str,
        before_revision: Option<u64>,
    ) -> Result<ControlHistoryPage, ControlError> {
        let stream = ControlStreamId::new(project, team, handoff)?;
        let state = self.load(&stream).await?;
        Ok(page_history(&state.history, before_revision))
    }

    /// Decides and appends an operator control command. Retries with the same `request_id` are
    /// idempotent. Authorization of the actor and existence of the handoff belong to the caller.
    pub async fn decide(
        &self,
        project: &str,
        team: &str,
        handoff: &str,
        command: ControlCommand,
    ) -> Result<ControlState, ControlError> {
        let stream = ControlStreamId::new(project, team, handoff)?;
        let decided = DecideControl::new(stream.clone(), command.clone())?;
        // JetStream deduplicates across subjects in a tenant stream.
        let key = format!("{stream}.{}", command.request_id);
        let command_id = CommandId::derive(&COMMAND_NAMESPACE, key.as_bytes());
        let actor = PrincipalId::new(command.actor.clone()).map_err(|_| ControlError::Invalid)?;
        match CommandExecution::new(&self.store, &decided)
            .with_command_id(command_id)
            .with_principal(CommandPrincipal::new(PrincipalKind::Person, actor))
            .with_replay_limit(ReplayLimit::new(LIMIT))
            .execute()
            .await
        {
            Ok(result) => Ok(result.state.view()),
            Err(CommandError::Decide(DecideControlError::AlreadyApplied)) => {
                let state = self.load(&stream).await?;
                already_applied(&state, &command)?;
                Ok(state.view())
            }
            Err(CommandError::Decide(DecideControlError::Control(error))) => Err(error),
            Err(CommandError::Append(source)) => {
                let state = self.load(&stream).await?;
                if state.decisions.contains_key(&command.request_id) {
                    already_applied(&state, &command)?;
                    Ok(state.view())
                } else if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict {
                    Err(ControlError::Conflict)
                } else {
                    Err(ControlError::Unavailable)
                }
            }
            Err(CommandError::PreconditionConflict(_)) => Err(ControlError::Conflict),
            Err(_) => Err(ControlError::Unavailable),
        }
    }

    async fn load(&self, stream: &ControlStreamId) -> Result<ControlAggregate, ControlError> {
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(LIMIT.get() + 2),
        )
        .await
        .map_err(|_| ControlError::Unavailable)?;
        if read.events.len() as u64 > LIMIT.get() + 1 {
            return Err(ControlError::Unavailable);
        }
        let mut state = ControlAggregate::default();
        let mut previous = None;
        for event in read.events {
            if event.stream_id() != stream.to_string() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(ControlError::Unavailable);
            }
            previous = Some(event.stream_position);
            let decoded = event
                .decode::<ControlEvent>()
                .map_err(|_| ControlError::Unavailable)?
                .into_decoded()
                .ok_or(ControlError::Unavailable)?;
            state = state.evolve(&decoded).map_err(|_| ControlError::Unavailable)?;
        }
        if previous != read.current_position {
            return Err(ControlError::Unavailable);
        }
        Ok(state)
    }
}

fn page_history(history: &[ControlDecision], before_revision: Option<u64>) -> ControlHistoryPage {
    let mut decisions: Vec<ControlDecision> = history
        .iter()
        .rev()
        .filter(|decision| before_revision.is_none_or(|before| decision.revision < before))
        .take(HISTORY_PAGE.saturating_add(1))
        .cloned()
        .collect();
    let next_before_revision = if decisions.len() > HISTORY_PAGE {
        decisions.truncate(HISTORY_PAGE);
        decisions.last().map(|decision| decision.revision).unwrap_or(0)
    } else {
        0
    };
    ControlHistoryPage {
        decisions,
        next_before_revision,
    }
}
