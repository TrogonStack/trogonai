//! Authenticated owner-side durable Agent placement commands.
//!
//! # Ownership (ADR 0025, ADR 0066)
//!
//! Hierarchy owns current Agent↔Project affiliation. This adapter opens the
//! tenant's protected placement JetStream history, fences commands with live
//! Project authority in `RESOURCE_HIERARCHY`, and appends only through the
//! placement Decider. Genesis `parent` on Agent or Project creation, Team
//! membership, and birth placement are never authority here.
//!
//! # Concurrency
//!
//! Reads are bounded. Callers supply `expected_revision` before decide: place
//! omits it only on virgin history and otherwise names the exact positive head;
//! move and remove always name a positive head. Appends use StreamUnchanged at
//! that head. Same-destination moves and already-missing removals confirm
//! without appending when the observed head still matches. Place and move keep
//! one history slot free for a later removal. A concurrent writer or a Project
//! that loses live standing between observation and commit fails closed as
//! Conflict or Denied.
//!
//! Only the trusted hierarchy owner constructs and drives this publisher. It
//! never creates the placement stream or the hierarchy bucket, never updates
//! the KV projection, and never grants Team hosts write access.

mod constants;
mod feed;
pub use feed::{AgentPlacementFeed, ApplyError as PlacementApplyError, CatchUpFailure as PlacementCatchUpFailure};
mod projection;
mod subjects;

pub use projection::AgentPlacementProjection;

use async_nats::jetstream;
use buffa::{Message as _, MessageName as _};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_agent_placement_domain::{
    AgentId as PlacementAgentId, AgentPlacementStateView, EvolveError, IdError, MoveAgent, MoveAgentError, PlaceAgent,
    PlaceAgentError, PlacementDecision, PlacementStreamId, ProjectId as PlacementProjectId, RemoveAgent,
    RemoveAgentError, TenantId as PlacementTenantId,
};
use trogon_decider::{Decider, Decision, Evolve};
use trogon_decider_nats::{
    JetStreamStore, JetStreamStoreError, StreamSubjectResolver, SubjectScope, require_protected_history,
};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, CommandId, Event as StreamEvent, Headers, ReadFrom, ReadStreamRequest,
    StreamAppend, StreamPosition, StreamRead, StreamWritePrecondition,
};
use trogon_team_service::TeamServiceError;
use trogonai_proto::hierarchy_agent_placements::v1alpha1::AgentPlacementEvent;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

#[cfg(test)]
use super::ObservationGate;
use super::{exact_id, project_key};
use crate::{authority::Authority, constants::RESOURCE_HIERARCHY, profile::isolated};

use constants::{COMMAND_NAMESPACE, HISTORY_LIMIT, OWNER_SERVICE};
use subjects::{PlacementSubjectError, PlacementSubjects};

const LIVE: &[u8] = b"live";

/// Slots kept free after place/move so a later removal can still append.
const REMOVAL_RESERVE: u64 = 1;

/// Existing protected Agent placement history the hierarchy owner may write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacementHistoryConfig {
    pub events_stream: String,
    pub snapshots_bucket: String,
    pub subject_prefix: String,
}

/// Host-facing view of one Agent's current placement after a command or read.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacementView {
    pub tenant: TenantId,
    pub agent: AgentId,
    pub project: Option<ProjectId>,
    /// Stream high-watermark when history exists; `None` when the Agent was never placed.
    pub revision: Option<u64>,
}

/// Trusted feed of place/move/remove commands into protected placement history.
///
/// Bound to one tenant. Every command names an exact Agent; foreign tenants and
/// Agents are refused before decide or append.
pub struct AgentPlacementOwner {
    tenant: TenantId,
    history: JetStreamStore<PlacementSubjects>,
    authority: Authority,
    #[cfg(test)]
    after_observation: std::sync::Mutex<Option<std::sync::Arc<ObservationGate>>>,
}

impl AgentPlacementOwner {
    /// Opens existing placement history and live Project authority for one tenant.
    ///
    /// Never creates or recreates the stream, snapshot bucket, or hierarchy
    /// bucket. Refuses an unsafe history profile.
    pub async fn open(
        js: &jetstream::Context,
        tenant: TenantId,
        history: PlacementHistoryConfig,
    ) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        if history.events_stream.is_empty() || history.snapshots_bucket.is_empty() || history.subject_prefix.is_empty()
        {
            return Err(TeamServiceError::InvalidInput);
        }
        let events = js
            .get_stream(&history.events_stream)
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        let scope = SubjectScope::new(history.subject_prefix.as_str()).map_err(|_| TeamServiceError::InvalidInput)?;
        require_history(&events.cached_info().config, &scope)?;
        let snapshots = js
            .get_key_value(&history.snapshots_bucket)
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        Ok(Self {
            tenant: tenant.clone(),
            history: JetStreamStore::builder(js.clone(), events, snapshots).with_subject_resolver(PlacementSubjects {
                tenant: tenant.value.clone(),
                scope,
            }),
            authority: Authority::open(js, RESOURCE_HIERARCHY).await?,
            #[cfg(test)]
            after_observation: std::sync::Mutex::new(None),
        })
    }

    /// Replay only this tenant's placement history for one exact Agent.
    pub async fn get(&self, agent: &AgentId) -> Result<PlacementView, TeamServiceError> {
        let stream = self.stream_id(agent)?;
        let standing = self.replay(&stream).await?;
        Ok(view(&self.tenant, agent, &standing.state, standing.head))
    }

    /// Place an Agent under a live Project, or refuse when already placed.
    ///
    /// `expected_revision` is omitted only for virgin history. Re-place after
    /// removal supplies the exact positive stream head.
    pub async fn place(
        &self,
        agent: &AgentId,
        project: &ProjectId,
        expected_revision: Option<u64>,
    ) -> Result<PlacementView, TeamServiceError> {
        if expected_revision == Some(0) {
            return Err(TeamServiceError::InvalidInput);
        }
        let issued = now_ms()?;
        let stream = self.stream_id(agent)?;
        let project_id = placement_project(project)?;
        let live = self.require_live_project(project).await?;
        let standing = self.replay(&stream).await?;
        #[cfg(test)]
        self.pause_after_observation().await;
        self.require_live_mark(project, live).await?;
        require_place_revision(expected_revision, standing.head)?;
        let command = PlaceAgent::new(stream.clone(), project_id);
        let committed = match PlaceAgent::decide_placement(&standing.state, &command).map_err(map_place)? {
            PlacementDecision::Confirm => return Err(TeamServiceError::Unavailable),
            PlacementDecision::Append(decision) => {
                require_history_room(standing.event_count, REMOVAL_RESERVE)?;
                let events = decision_events(decision)?;
                Some(self.append(&stream, standing.head, events, issued).await?)
            }
        };
        self.require_live_mark(project, live).await?;
        self.confirm_unchanged(&stream, committed).await?;
        Ok(PlacementView {
            tenant: self.tenant.clone(),
            agent: agent.clone(),
            project: Some(project.clone()),
            revision: committed.map(StreamPosition::as_u64),
        })
    }

    /// Move a placed Agent to another live Project.
    ///
    /// `expected_revision` is the exact positive stream head. Same-destination
    /// moves with a matching explicit source confirm without appending when that
    /// head still holds.
    pub async fn move_agent(
        &self,
        agent: &AgentId,
        source: &ProjectId,
        destination: &ProjectId,
        expected_revision: u64,
    ) -> Result<PlacementView, TeamServiceError> {
        if expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let issued = now_ms()?;
        let stream = self.stream_id(agent)?;
        let source_id = placement_project(source)?;
        let destination_id = placement_project(destination)?;
        let live = self.require_live_project(destination).await?;
        let standing = self.replay(&stream).await?;
        #[cfg(test)]
        self.pause_after_observation().await;
        self.require_live_mark(destination, live).await?;
        require_exact_revision(expected_revision, standing.head)?;
        let command = MoveAgent::new(stream.clone(), source_id, destination_id);
        let committed = match MoveAgent::decide_placement(&standing.state, &command).map_err(map_move)? {
            PlacementDecision::Confirm => standing.head,
            PlacementDecision::Append(decision) => {
                require_history_room(standing.event_count, REMOVAL_RESERVE)?;
                let events = decision_events(decision)?;
                Some(self.append(&stream, standing.head, events, issued).await?)
            }
        };
        self.require_live_mark(destination, live).await?;
        self.confirm_unchanged(&stream, committed).await?;
        Ok(PlacementView {
            tenant: self.tenant.clone(),
            agent: agent.clone(),
            project: Some(destination.clone()),
            revision: committed.map(StreamPosition::as_u64),
        })
    }

    /// Remove current placement.
    ///
    /// `expected_revision` is the exact positive stream head. Already-missing
    /// Agents confirm without append when that head still holds.
    pub async fn remove(
        &self,
        agent: &AgentId,
        source: &ProjectId,
        expected_revision: u64,
    ) -> Result<PlacementView, TeamServiceError> {
        if expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let issued = now_ms()?;
        let stream = self.stream_id(agent)?;
        let source_id = placement_project(source)?;
        let standing = self.replay(&stream).await?;
        #[cfg(test)]
        self.pause_after_observation().await;
        require_exact_revision(expected_revision, standing.head)?;
        let command = RemoveAgent::new(stream.clone(), source_id);
        let committed = match RemoveAgent::decide_placement(&standing.state, &command).map_err(map_remove)? {
            PlacementDecision::Confirm => standing.head,
            PlacementDecision::Append(decision) => {
                require_history_room(standing.event_count, 0)?;
                let events = decision_events(decision)?;
                Some(self.append(&stream, standing.head, events, issued).await?)
            }
        };
        self.confirm_unchanged(&stream, committed).await?;
        Ok(PlacementView {
            tenant: self.tenant.clone(),
            agent: agent.clone(),
            project: None,
            revision: committed.map(StreamPosition::as_u64),
        })
    }

    fn stream_id(&self, agent: &AgentId) -> Result<PlacementStreamId, TeamServiceError> {
        if !exact_id(&agent.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let tenant = PlacementTenantId::parse(self.tenant.value.clone()).map_err(map_id)?;
        let agent_id = PlacementAgentId::parse(agent.value.clone()).map_err(map_id)?;
        Ok(PlacementStreamId::new(tenant, agent_id))
    }

    async fn require_live_project(&self, project: &ProjectId) -> Result<LiveMark, TeamServiceError> {
        if !exact_id(&project.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = project_key(&self.tenant, project);
        let Some(entry) = self.authority.read(&key).await? else {
            return Err(TeamServiceError::Denied);
        };
        if entry.value.as_ref() != LIVE {
            return Err(TeamServiceError::Denied);
        }
        Ok(LiveMark {
            revision: entry.revision,
        })
    }

    async fn require_live_mark(&self, project: &ProjectId, expected: LiveMark) -> Result<(), TeamServiceError> {
        let key = project_key(&self.tenant, project);
        let Some(entry) = self.authority.read(&key).await? else {
            return Err(TeamServiceError::Conflict);
        };
        if entry.value.as_ref() != LIVE || entry.revision != expected.revision {
            return Err(TeamServiceError::Conflict);
        }
        Ok(())
    }

    async fn replay(&self, stream: &PlacementStreamId) -> Result<Standing, TeamServiceError> {
        let max = HISTORY_LIMIT.get();
        let history = self
            .history
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: stream,
                    from: ReadFrom::Beginning,
                },
                max + 1,
            )
            .await
            .map_err(map_store)?;
        let event_count = history.events.len() as u64;
        if event_count > max {
            return Err(TeamServiceError::HistoryLimit);
        }
        let mut state = AgentPlacementStateView::default();
        let mut previous = None;
        for record in history.events {
            if record.stream_id() != stream.to_string() || previous.is_some_and(|p| p >= record.stream_position) {
                return Err(TeamServiceError::InvalidHistory);
            }
            previous = Some(record.stream_position);
            if record.event.r#type != AgentPlacementEvent::FULL_NAME {
                return Err(TeamServiceError::InvalidHistory);
            }
            let event = AgentPlacementEvent::decode_from_slice(&record.event.content)
                .map_err(|_| TeamServiceError::InvalidHistory)?;
            state = state.evolve(&event).map_err(map_evolve)?;
            // Fold identity must stay on this exact tenant+Agent; foreign facts
            // are malformed history, not a later decide-time mismatch.
            if let Some(tenant) = state.tenant()
                && tenant.as_str() != stream.tenant().as_str()
            {
                return Err(TeamServiceError::InvalidHistory);
            }
            if let Some(agent) = state.agent_id()
                && agent.as_str() != stream.agent_id().as_str()
            {
                return Err(TeamServiceError::InvalidHistory);
            }
        }
        if previous != history.current_position {
            return Err(TeamServiceError::InvalidHistory);
        }
        Ok(Standing {
            state,
            head: history.current_position,
            event_count,
        })
    }

    async fn append(
        &self,
        stream: &PlacementStreamId,
        tip: Option<StreamPosition>,
        events: Vec<AgentPlacementEvent>,
        issued: u64,
    ) -> Result<StreamPosition, TeamServiceError> {
        let [event] = events.as_slice() else {
            return Err(TeamServiceError::Unavailable);
        };
        // The transition at this exact subject head is the command's business
        // key. A later re-placement has a distinct head even after an ABA move.
        let content = event.encode_to_vec();
        let mut key = tip.map_or(0, StreamPosition::as_u64).to_be_bytes().to_vec();
        key.extend_from_slice(&content);
        let command = CommandId::derive(&COMMAND_NAMESPACE, &key);
        let produced = now_ms()?.to_string();
        let headers = Headers::from_entries([
            ("actor-kind", "service"),
            ("actor-id", OWNER_SERVICE),
            ("command-id", &command.to_string()),
            ("issued-at-ms", &issued.to_string()),
            ("produced-at-ms", &produced),
            ("occurred-at-ms", &produced),
        ])
        .map_err(|_| TeamServiceError::Unavailable)?;
        let envelope = StreamEvent {
            id: command.event_id(0),
            r#type: AgentPlacementEvent::FULL_NAME.to_owned(),
            content,
            headers,
        };
        let result = self
            .history
            .append_stream(AppendStreamRequest {
                stream_id: stream,
                stream_write_precondition: StreamWritePrecondition::from(tip),
                events: vec![envelope],
            })
            .await;
        match result {
            Ok(response) => Ok(response.stream_position),
            Err(error) if self.history.classify_append_failure(&error) == AppendFailure::WriteConflict => {
                Err(TeamServiceError::Conflict)
            }
            Err(_) => {
                // An atomic publish can lose its acknowledgment or collide with
                // the same message ID. Never resend. A changed head invalidates
                // the caller's revision regardless of which attempt committed.
                self.confirm_unchanged(stream, tip).await?;
                Err(TeamServiceError::Unavailable)
            }
        }
    }

    /// Confirm StreamUnchanged without appending. Missing streams stay missing.
    async fn confirm_unchanged(
        &self,
        stream: &PlacementStreamId,
        expected: Option<StreamPosition>,
    ) -> Result<(), TeamServiceError> {
        let current = self
            .history
            .subject_resolver()
            .resolve_subject_state(self.history.events_stream(), stream)
            .await
            .map_err(map_subject)?;
        if current.current_position != expected {
            return Err(TeamServiceError::Conflict);
        }
        Ok(())
    }

    #[cfg(test)]
    async fn pause_after_observation(&self) {
        let gate = self
            .after_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(gate) = gate {
            gate.pause().await;
        }
    }

    #[cfg(test)]
    fn arm_after_observation(&self) -> std::sync::Arc<ObservationGate> {
        let gate = std::sync::Arc::new(ObservationGate::default());
        *self
            .after_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::sync::Arc::clone(&gate));
        gate
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LiveMark {
    revision: u64,
}

struct Standing {
    state: AgentPlacementStateView,
    head: Option<StreamPosition>,
    event_count: u64,
}

fn now_ms() -> Result<u64, TeamServiceError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TeamServiceError::Unavailable)?
        .as_millis()
        .try_into()
        .map_err(|_| TeamServiceError::Unavailable)
}

fn require_place_revision(
    expected_revision: Option<u64>,
    observed: Option<StreamPosition>,
) -> Result<(), TeamServiceError> {
    match (expected_revision, observed.map(StreamPosition::as_u64)) {
        (None, None) => Ok(()),
        (Some(expected), Some(observed)) if expected == observed => Ok(()),
        _ => Err(TeamServiceError::Conflict),
    }
}

fn require_exact_revision(expected_revision: u64, observed: Option<StreamPosition>) -> Result<(), TeamServiceError> {
    match observed.map(StreamPosition::as_u64) {
        Some(observed) if observed == expected_revision => Ok(()),
        _ => Err(TeamServiceError::Conflict),
    }
}

fn require_history_room(event_count: u64, reserved_after: u64) -> Result<(), TeamServiceError> {
    let next = event_count.checked_add(1).ok_or(TeamServiceError::HistoryLimit)?;
    let max_next = HISTORY_LIMIT.get().saturating_sub(reserved_after);
    if next > max_next {
        return Err(TeamServiceError::HistoryLimit);
    }
    Ok(())
}

fn view(
    tenant: &TenantId,
    agent: &AgentId,
    state: &AgentPlacementStateView,
    head: Option<StreamPosition>,
) -> PlacementView {
    PlacementView {
        tenant: tenant.clone(),
        agent: agent.clone(),
        project: state.project_id().map(|project| ProjectId {
            value: project.as_str().to_owned(),
        }),
        revision: head.map(StreamPosition::as_u64),
    }
}

fn placement_project(project: &ProjectId) -> Result<PlacementProjectId, TeamServiceError> {
    PlacementProjectId::parse(project.value.clone()).map_err(map_id)
}

fn decision_events<C>(decision: Decision<C>) -> Result<Vec<C::Event>, TeamServiceError>
where
    C: Decider,
{
    match decision {
        Decision::Events(events) => Ok(events.into_vec()),
        _ => Err(TeamServiceError::Unavailable),
    }
}

fn require_history(config: &jetstream::stream::Config, scope: &SubjectScope) -> Result<(), TeamServiceError> {
    require_protected_history(config).map_err(|_| TeamServiceError::Unavailable)?;
    if config.subjects != [scope.pattern()] || !isolated(config) {
        return Err(TeamServiceError::Unavailable);
    }
    Ok(())
}

fn map_id(_: IdError) -> TeamServiceError {
    TeamServiceError::InvalidInput
}

fn map_subject(error: PlacementSubjectError) -> TeamServiceError {
    TeamServiceError::from(error)
}

fn map_store(error: JetStreamStoreError<PlacementSubjectError>) -> TeamServiceError {
    match error {
        JetStreamStoreError::ResolveSubject(inner) => map_subject(inner),
        _ => TeamServiceError::Unavailable,
    }
}

fn map_evolve(_: EvolveError) -> TeamServiceError {
    TeamServiceError::InvalidHistory
}

fn map_place(error: PlaceAgentError) -> TeamServiceError {
    match error {
        PlaceAgentError::AlreadyPlaced { .. } | PlaceAgentError::IdentityMismatch { .. } => TeamServiceError::Denied,
    }
}

fn map_move(error: MoveAgentError) -> TeamServiceError {
    match error {
        MoveAgentError::NotPlaced { .. } => TeamServiceError::NotFound,
        MoveAgentError::SourceMismatch { .. }
        | MoveAgentError::IdentityMismatch { .. }
        | MoveAgentError::Confirm { .. } => TeamServiceError::Denied,
    }
}

fn map_remove(error: RemoveAgentError) -> TeamServiceError {
    match error {
        RemoveAgentError::SourceMismatch { .. }
        | RemoveAgentError::IdentityMismatch { .. }
        | RemoveAgentError::Confirm { .. } => TeamServiceError::Denied,
    }
}

#[cfg(test)]
mod tests;
