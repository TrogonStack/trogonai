use std::num::NonZeroU32;

use async_nats::jetstream;
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, CommandId, CommandPrincipal, Evolve, PrincipalId, PrincipalKind,
    ReadFrom, ReadStreamRequest, ReplayLimit, StreamAppend, read_stream_for_execution,
};

use super::RouteError;
use super::aggregate::RouteAggregate;
use super::config::RouteStoreConfig;
use super::constants::{COMMAND_NAMESPACE, LIMIT};
use super::decider::{DecideRoute, DecideRouteError, already_applied};
use super::event::RouteEvent;
use super::store::RouteJetStreamStore;
use super::stream_id::RouteStreamId;
use super::types::{RouteCommand, RouteState};

/// Durable, tenant-scoped direct-message routing policy for Teams.
#[derive(Clone)]
pub struct TeamRoutes {
    store: RouteJetStreamStore,
}

impl TeamRoutes {
    /// Opens (or validates) the protected Team route history for `tenant`.
    pub async fn open(js: jetstream::Context, tenant: &str, capacity: NonZeroU32) -> Result<Self, RouteError> {
        let config = RouteStoreConfig::new(tenant, capacity)?;
        Ok(Self {
            store: RouteJetStreamStore::open(js, &config).await?,
        })
    }

    /// Replays protected history for one Team. Untouched Teams are mesh at revision 1.
    pub async fn read(&self, project: &str, team: &str) -> Result<RouteState, RouteError> {
        let stream = RouteStreamId::new(project, team)?;
        Ok(self.load(&stream).await?.view())
    }

    /// Records a direct-message routing decision. Retries with the same `request_id` are
    /// idempotent. Authorization of the actor and pair policy belong to the caller.
    pub async fn set(&self, command: RouteCommand) -> Result<RouteState, RouteError> {
        let stream = RouteStreamId::new(&command.project, &command.team)?;
        let decided = DecideRoute::new(stream.clone(), command.clone())?;
        // JetStream deduplicates across subjects in a tenant stream.
        let key = format!("{stream}.{}", command.request_id);
        let command_id = CommandId::derive(&COMMAND_NAMESPACE, key.as_bytes());
        let actor = PrincipalId::new(command.actor.clone()).map_err(|_| RouteError::InvalidInput)?;
        match CommandExecution::new(&self.store, &decided)
            .with_command_id(command_id)
            .with_principal(CommandPrincipal::new(PrincipalKind::Person, actor))
            .with_replay_limit(ReplayLimit::new(LIMIT))
            .execute()
            .await
        {
            Ok(result) => Ok(result.state.view()),
            Err(CommandError::Decide(DecideRouteError::AlreadyApplied)) => {
                let state = self.load(&stream).await?;
                already_applied(&state, &command)?;
                Ok(state.view())
            }
            Err(CommandError::Decide(DecideRouteError::Route(error))) => Err(error),
            Err(CommandError::Append(source)) => {
                let state = self.load(&stream).await?;
                if state.decisions.contains_key(&command.request_id) {
                    already_applied(&state, &command)?;
                    Ok(state.view())
                } else if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict {
                    Err(RouteError::Conflict)
                } else {
                    Err(RouteError::Unavailable)
                }
            }
            Err(CommandError::PreconditionConflict(_)) => Err(RouteError::Conflict),
            Err(CommandError::ReplayLimitExceeded(_)) => Err(RouteError::HistoryLimit),
            Err(CommandError::ReadStream(_)) => Err(RouteError::Unavailable),
            Err(_) => Err(RouteError::Unavailable),
        }
    }

    async fn load(&self, stream: &RouteStreamId) -> Result<RouteAggregate, RouteError> {
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(LIMIT.get() + 2),
        )
        .await
        .map_err(|_| RouteError::Unavailable)?;
        if read.events.len() as u64 > LIMIT.get() + 1 {
            return Err(RouteError::HistoryLimit);
        }
        let mut state = RouteAggregate::default();
        let mut previous = None;
        for event in read.events {
            if event.stream_id() != stream.to_string() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(RouteError::InvalidHistory);
            }
            previous = Some(event.stream_position);
            let decoded = event
                .decode::<RouteEvent>()
                .map_err(|_| RouteError::InvalidHistory)?
                .into_decoded()
                .ok_or(RouteError::InvalidHistory)?;
            if decoded.project != stream.project || decoded.team != stream.team {
                return Err(RouteError::InvalidHistory);
            }
            state = state.evolve(&decoded).map_err(|error| match error {
                RouteError::InvalidInput => RouteError::InvalidHistory,
                other => other,
            })?;
        }
        if previous != read.current_position {
            return Err(RouteError::InvalidHistory);
        }
        Ok(state)
    }
}
