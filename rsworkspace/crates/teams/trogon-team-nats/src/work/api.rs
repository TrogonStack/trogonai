use futures::StreamExt as _;
use std::collections::BTreeSet;
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, Decider, Headers, ReadFrom, ReadStreamRequest, ReplayLimit,
    StreamAppend, StreamRead, read_stream_for_execution,
};
use trogon_team::{
    CancelWork, CapabilityId, ClaimWork, CompleteWork, CorrelationId, FencingToken, OfferWork, RenewWork, RoleId,
    TaskId, WORK_HISTORY_LIMIT, WorkError, WorkEvent, WorkPhase, WorkScope, WorkSnapshot, WorkState, WorkStreamId,
};

use crate::{RoleAssignment, WorkLimit};

use super::ordered_scan::map_ordered_bounded;
use super::store::{WorkJetStreamStore, WorkListError};

// Only the first validated event can establish who originated the offer.
// Keep this internal to avoid exposing event headers in WorkView.
struct OfferOrigin {
    correlation: CorrelationId,
    automatic: bool,
}

/// Live claim units rebuilt from one Team Work history scan.
///
/// `agent_units` covers only the caller's unexpired claims. `team_units` and
/// `team_claims` cover every Agent in the same tenant/project/team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkReservations {
    pub agent_units: u64,
    pub team_units: u64,
    pub team_claims: u64,
    /// Final claim units for completed tasks, excluding cancelled and expired attempts.
    pub completed_units: u64,
}

impl WorkReservations {
    /// Zero permits renewal at the ceiling. None means a cut left the
    /// Team over a limit, so even extensions must wait.
    pub fn remaining(&self, limit: &WorkLimit) -> Option<u64> {
        let concurrent = limit.team_units.checked_sub(self.team_units)?;
        let cumulative = limit
            .cumulative_units
            .checked_sub(self.completed_units)?
            .checked_sub(self.team_units)?;
        let slots = limit.team_claims.checked_sub(self.team_claims)?;
        Some(if slots == 0 { 0 } else { concurrent.min(cumulative) })
    }
}

/// Host-facing view of one work stream after a command or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkView {
    pub stream: WorkStreamId,
    pub snapshot: WorkSnapshot,
}

impl WorkView {
    pub fn revision(&self) -> Option<u64> {
        self.snapshot.revision
    }

    pub fn fencing_token(&self) -> Option<FencingToken> {
        match &self.snapshot.phase {
            WorkPhase::Claimed { fencing_token, .. } | WorkPhase::Completed { fencing_token, .. } => {
                Some(*fencing_token)
            }
            WorkPhase::Cancelled {
                fencing_token: Some(token),
                ..
            } => Some(*token),
            WorkPhase::Missing
            | WorkPhase::Offered { .. }
            | WorkPhase::Cancelled {
                fencing_token: None, ..
            } => None,
        }
    }

    pub fn phase(&self) -> &WorkPhase {
        &self.snapshot.phase
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WorkDispatchError {
    #[error(transparent)]
    Decide(#[from] WorkError),
    #[error("work changed since the supplied revision")]
    Conflict,
    #[error("work history exceeds the replay limit")]
    HistoryLimit,
    #[error("work history is invalid")]
    InvalidHistory,
    #[error("work store is unavailable")]
    Unavailable,
}

/// Trusted-host API over a Decider-backed work store.
#[derive(Clone)]
pub struct WorkApi<S> {
    store: S,
    headers: Headers,
}

impl<S> WorkApi<S> {
    pub fn new(store: S) -> Self {
        Self {
            store,
            headers: Headers::empty(),
        }
    }

    /// Bind trusted event metadata to this request only.
    pub fn with_headers(mut self, headers: Headers) -> Self {
        self.headers = headers;
        self
    }

    pub fn store(&self) -> &S {
        &self.store
    }
}

impl<S> WorkApi<S>
where
    S: StreamRead<WorkStreamId> + StreamAppend<WorkStreamId>,
{
    pub async fn offer(&self, command: OfferWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn claim(&self, command: ClaimWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn renew(&self, command: RenewWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn complete(&self, command: CompleteWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn cancel(&self, command: CancelWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn get(&self, stream: &WorkStreamId) -> Result<WorkView, WorkDispatchError> {
        Ok(self.load_validated(stream).await?.0)
    }

    /// Return the original private recipient only for a matching, host-issued
    /// offer. A deterministic task ID alone is insufficient evidence.
    pub async fn automatic_recipient(
        &self,
        stream: &WorkStreamId,
        correlation: &str,
    ) -> Result<Option<trogon_team::PrivateRecipient>, WorkDispatchError> {
        Ok(self
            .automatic_work(stream, correlation)
            .await?
            .and_then(|view| view.snapshot.private_recipient))
    }

    /// Validate the original policy offer and read its current state in one replay.
    /// Cancellation does not retain the correlation in the terminal phase.
    pub async fn automatic_work(
        &self,
        stream: &WorkStreamId,
        correlation: &str,
    ) -> Result<Option<WorkView>, WorkDispatchError> {
        match self.load_validated(stream).await {
            Ok((view, Some(origin)))
                if origin.automatic
                    && origin.correlation.as_str() == correlation
                    && view.snapshot.private_recipient.is_some() =>
            {
                Ok(Some(view))
            }
            Ok(_) | Err(WorkDispatchError::Decide(WorkError::MissingWork)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Full validated replay used by [`Self::get`], plus the original offer correlation.
    async fn load_validated(
        &self,
        stream: &WorkStreamId,
    ) -> Result<(WorkView, Option<OfferOrigin>), WorkDispatchError> {
        let max = WORK_HISTORY_LIMIT.get();
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(max + 1),
        )
        .await
        .map_err(|_| WorkDispatchError::Unavailable)?;
        if read.events.len() as u64 > max {
            return Err(WorkDispatchError::HistoryLimit);
        }
        let mut previous = None;
        let mut decoded_events = Vec::with_capacity(read.events.len());
        let mut origin = None;
        for event in read.events {
            if event.stream_id() != stream.as_ref() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(WorkDispatchError::InvalidHistory);
            }
            previous = Some(event.stream_position);
            let headers = &event.event.headers;
            let automatic = decoded_events.is_empty()
                && headers.get_str("actor-kind") == Some("service")
                && headers.get_str("actor-id") == Some("team-private-offers")
                && headers
                    .get_str("policy-revision")
                    .and_then(|s| s.parse::<u64>().ok())
                    .is_some_and(|v| v > 0);
            let decoded = event
                .decode::<WorkEvent>()
                .map_err(|_| WorkDispatchError::InvalidHistory)?
                .into_decoded()
                .ok_or(WorkDispatchError::InvalidHistory)?;
            if decoded_events.is_empty() {
                match &decoded {
                    WorkEvent::Offered(offered) => {
                        origin = Some(OfferOrigin {
                            correlation: offered.correlation.clone(),
                            automatic: false,
                        });
                    }
                    WorkEvent::PrivateOffered(private) => {
                        origin = Some(OfferOrigin {
                            correlation: private.offered.correlation.clone(),
                            automatic,
                        });
                    }
                    WorkEvent::Claimed(_)
                    | WorkEvent::Renewed(_)
                    | WorkEvent::Completed(_)
                    | WorkEvent::Cancelled(_) => {}
                }
            }
            decoded_events.push(decoded);
        }
        if previous != read.current_position {
            return Err(WorkDispatchError::InvalidHistory);
        }
        if previous.is_none() {
            return Err(WorkError::MissingWork.into());
        }
        // Reject cross-scope or otherwise untrusted history before returning a snapshot.
        let state = WorkState::replay(stream, &decoded_events).map_err(|error| match error {
            WorkError::WrongStream | WorkError::InvalidRevision | WorkError::InvalidSnapshot => {
                WorkDispatchError::InvalidHistory
            }
            WorkError::HistoryLimit => WorkDispatchError::HistoryLimit,
            other => WorkDispatchError::Decide(other),
        })?;
        Ok((
            WorkView {
                stream: stream.clone(),
                snapshot: state.snapshot().clone(),
            },
            origin,
        ))
    }

    async fn execute<C>(&self, command: &C) -> Result<WorkView, WorkDispatchError>
    where
        C: Decider<StreamId = WorkStreamId, State = WorkState, Event = WorkEvent, DecideError = WorkError> + Sync,
    {
        let stream = command.stream_id().clone();
        match CommandExecution::new(&self.store, command)
            .with_headers(self.headers.clone())
            .with_replay_limit(ReplayLimit::new(WORK_HISTORY_LIMIT))
            .execute()
            .await
        {
            Ok(result) => Ok(WorkView {
                stream,
                snapshot: result.state.snapshot().clone(),
            }),
            Err(CommandError::Decide(WorkError::Idempotent)) => self.get(&stream).await,
            Err(CommandError::PreconditionConflict(_)) => Err(WorkDispatchError::Conflict),
            Err(CommandError::Decide(error)) => Err(WorkDispatchError::Decide(error)),
            Err(CommandError::Append(source))
                if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict =>
            {
                // A concurrent writer won. Retrying the same offer or result yields Idempotent.
                Err(WorkDispatchError::Conflict)
            }
            Err(CommandError::ReadStream(_)) | Err(CommandError::Append(_)) | Err(CommandError::Overloaded(_)) => {
                Err(WorkDispatchError::Unavailable)
            }
            Err(CommandError::ReplayLimitExceeded(_)) => Err(WorkDispatchError::HistoryLimit),
            Err(_) => Err(WorkDispatchError::InvalidHistory),
        }
    }
}

impl WorkApi<WorkJetStreamStore> {
    /// Sum of claim budgets held by `assignment.agent_id` under this team scope.
    ///
    /// Counts every unexpired claimed task for that agent in the exact
    /// tenant/project/team, regardless of the roles on those claims. Completed,
    /// cancelled, and expired claims contribute nothing.
    pub async fn reserved_budget(
        &self,
        assignment: &RoleAssignment,
        now_ms: u64,
        max_tasks: usize,
    ) -> Result<u64, WorkListError> {
        Ok(self
            .inspect_team_work(assignment, now_ms, max_tasks, false, |_| {})
            .await?
            .agent_units)
    }

    /// Cross-Agent reservation totals for one Team Work history scan.
    ///
    /// Rebuilds caller and Team-wide active claim units from the same bounded
    /// validated subject list as [`Self::reserved_budget`]. Completed units are
    /// counted separately. Cancelled and expired claims contribute nothing.
    pub async fn reservations(
        &self,
        assignment: &RoleAssignment,
        now_ms: u64,
        max_tasks: usize,
    ) -> Result<WorkReservations, WorkListError> {
        self.inspect_team_work(assignment, now_ms, max_tasks, true, |_| {})
            .await
    }

    /// Whether this team already has work whose original offer correlation matches.
    ///
    /// Scans a bounded subject list with the store tenant, then replays each stream
    /// with the same validation as [`Self::get`]. Matches the correlation from the
    /// original offered or private-offered event even after cancel or complete, so
    /// automatic host offers can avoid duplicating a signed manual one. When no
    /// match is found and the scan is already at `max_tasks`, returns
    /// [`WorkListError::Overflow`] because another offer cannot be added safely.
    pub async fn has_offer_for(
        &self,
        project: &str,
        team: &str,
        correlation: &str,
        max_tasks: usize,
    ) -> Result<bool, WorkListError> {
        let remaining = self
            .without_offers(project, team, BTreeSet::from([correlation.to_owned()]), max_tasks)
            .await?;
        Ok(remaining.is_empty())
    }

    /// Filter a bounded page of handoffs in one validated Work scan.
    /// Only a complete scan can establish that an offer never existed.
    pub async fn without_offers(
        &self,
        project: &str,
        team: &str,
        mut candidates: BTreeSet<String>,
        max_tasks: usize,
    ) -> Result<BTreeSet<String>, WorkListError> {
        if candidates.is_empty() {
            return Ok(candidates);
        }
        let tasks = self.store.list_tasks(project, team, max_tasks).await?;
        let task_count = tasks.len();
        let mut reads = map_ordered_bounded(tasks, |task| self.read_listed_task(project, team, task));
        while let Some(result) = reads.next().await {
            let (_, offer) = result?;
            if let Some(found) = offer {
                candidates.remove(found.correlation.as_str());
                if candidates.is_empty() {
                    return Ok(candidates);
                }
            }
        }
        if task_count >= max_tasks {
            Err(WorkListError::Overflow)
        } else {
            Ok(candidates)
        }
    }

    /// Bounded eligible offers for one already-resolved role assignment.
    ///
    /// Enumerates team-scoped work subjects with a hard scan cap, then returns only
    /// claimable [`WorkView`]s whose offer budget fits the remaining
    /// `claim_capacity` after subtracting this agent's reserved claims. Never
    /// mutates work and never trusts caller-supplied task IDs. Fails closed when
    /// more subjects exist than `max_tasks` or reserved budgets overflow.
    pub async fn list_eligible(
        &self,
        assignment: &RoleAssignment,
        now_ms: u64,
        max_tasks: usize,
    ) -> Result<Vec<WorkView>, WorkListError> {
        self.list_eligible_inner(assignment, now_ms, max_tasks, None).await
    }

    /// Bounded eligible offers under Team-wide concurrent claim ceilings.
    ///
    /// Applies the same agent capacity filter as [`Self::list_eligible`], then
    /// also requires remaining Team budget units and an open claim slot across
    /// Agents. Ceilings already at or below current usage yield an empty page.
    /// Uses one reservation scan; never mutates work.
    pub async fn list_eligible_with_limits(
        &self,
        assignment: &RoleAssignment,
        now_ms: u64,
        max_tasks: usize,
        limit: &WorkLimit,
    ) -> Result<Vec<WorkView>, WorkListError> {
        self.list_eligible_inner(assignment, now_ms, max_tasks, Some(limit))
            .await
    }

    async fn list_eligible_inner(
        &self,
        assignment: &RoleAssignment,
        now_ms: u64,
        max_tasks: usize,
        team_limits: Option<&WorkLimit>,
    ) -> Result<Vec<WorkView>, WorkListError> {
        if assignment.tenant_id != self.store.tenant().value {
            return Err(WorkListError::InvalidScope);
        }
        if assignment.expires_at <= now_ms {
            return Ok(Vec::new());
        }
        let mut offers = Vec::new();
        let reserved = self
            .inspect_team_work(assignment, now_ms, max_tasks, team_limits.is_some(), |view| {
                if is_role_eligible(&view, assignment, now_ms) {
                    offers.push(view);
                }
            })
            .await?;
        let mut remaining = assignment.claim_capacity.saturating_sub(reserved.agent_units);
        if let Some(limit) = team_limits {
            if limit.expires_at <= now_ms {
                return Ok(Vec::new());
            }
            remaining = remaining.min(reserved.remaining(limit).unwrap_or(0));
        }
        offers.retain(|view| offer_fits_capacity(view, remaining));
        Ok(offers)
    }

    async fn read_listed_task(
        &self,
        project: &str,
        team: &str,
        task: String,
    ) -> Result<(WorkView, Option<OfferOrigin>), WorkListError> {
        let tenant = self.store.tenant().value.as_str();
        let task = TaskId::new(task).map_err(|_| WorkListError::Subject)?;
        let scope = WorkScope::new(tenant, project, team, task).map_err(|_| WorkListError::Subject)?;
        let stream = WorkStreamId::try_from(scope).map_err(|_| WorkListError::Subject)?;
        let (view, origin) = self.load_validated(&stream).await.map_err(work_list_read_error)?;
        let scope = view.stream.scope();
        if scope.tenant_id != tenant || scope.project_id != project || scope.team_id != team {
            return Err(WorkListError::InvalidHistory);
        }
        Ok((view, origin))
    }

    // Visiting offers during the reservation scan avoids a second replay.
    // Direct claims need only the totals, so they retain no other task data.
    async fn inspect_team_work(
        &self,
        assignment: &RoleAssignment,
        now_ms: u64,
        max_tasks: usize,
        include_team: bool,
        mut visit: impl FnMut(WorkView),
    ) -> Result<WorkReservations, WorkListError> {
        if assignment.tenant_id != self.store.tenant().value {
            return Err(WorkListError::InvalidScope);
        }
        let tasks = self
            .store
            .list_tasks(&assignment.project_id, &assignment.team_id, max_tasks)
            .await?;
        let mut reserved = WorkReservations::default();
        let mut reads = map_ordered_bounded(tasks, |task| {
            self.read_listed_task(&assignment.project_id, &assignment.team_id, task)
        });
        while let Some(result) = reads.next().await {
            let (view, _) = result?;
            if let Some((caller, budget)) = active_reservation(&view, now_ms) {
                if include_team {
                    reserved.team_units = reserved.team_units.checked_add(budget).ok_or(WorkListError::Overflow)?;
                    reserved.team_claims = reserved.team_claims.checked_add(1).ok_or(WorkListError::Overflow)?;
                }
                if caller == assignment.agent_id {
                    reserved.agent_units = reserved
                        .agent_units
                        .checked_add(budget)
                        .ok_or(WorkListError::Overflow)?;
                }
            } else if include_team && let WorkPhase::Completed { claim_budget, .. } = view.phase() {
                let budget = claim_budget.ok_or(WorkListError::InvalidHistory)?;
                reserved.completed_units = reserved
                    .completed_units
                    .checked_add(budget.get())
                    .ok_or(WorkListError::Overflow)?;
            }
            visit(view);
        }
        Ok(reserved)
    }
}

fn work_list_read_error(error: WorkDispatchError) -> WorkListError {
    match error {
        WorkDispatchError::HistoryLimit => WorkListError::HistoryLimit,
        WorkDispatchError::InvalidHistory | WorkDispatchError::Decide(WorkError::MissingWork) => {
            WorkListError::InvalidHistory
        }
        WorkDispatchError::Unavailable | WorkDispatchError::Conflict | WorkDispatchError::Decide(_) => {
            WorkListError::Unavailable
        }
    }
}

fn active_reservation(view: &WorkView, now_ms: u64) -> Option<(&str, u64)> {
    match view.phase() {
        WorkPhase::Claimed {
            caller,
            budget,
            expires_at,
            ..
        } if expires_at.get() > now_ms => Some((caller.as_str(), budget.get())),
        WorkPhase::Missing
        | WorkPhase::Offered { .. }
        | WorkPhase::Claimed { .. }
        | WorkPhase::Completed { .. }
        | WorkPhase::Cancelled { .. } => None,
    }
}

fn is_role_eligible(view: &WorkView, assignment: &RoleAssignment, now_ms: u64) -> bool {
    if view.snapshot.private_recipient.as_ref().is_some_and(|recipient| {
        recipient.caller().as_str() != assignment.agent_id || recipient.agent_revision() != assignment.agent_revision
    }) {
        return false;
    }
    match view.phase() {
        WorkPhase::Offered {
            role,
            required_capabilities,
            ..
        } => matches_offer_roles(role, required_capabilities, assignment),
        WorkPhase::Claimed {
            role,
            required_capabilities,
            expires_at,
            ..
        } if expires_at.get() <= now_ms => matches_offer_roles(role, required_capabilities, assignment),
        WorkPhase::Missing | WorkPhase::Claimed { .. } | WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => {
            false
        }
    }
}

fn offer_fits_capacity(view: &WorkView, available_capacity: u64) -> bool {
    let budget = match view.phase() {
        WorkPhase::Offered { budget, .. } => budget.get(),
        WorkPhase::Claimed { offer_budget, .. } => offer_budget.get(),
        WorkPhase::Missing | WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => return false,
    };
    budget > 0 && budget <= available_capacity
}

fn matches_offer_roles(role: &RoleId, required_capabilities: &[CapabilityId], assignment: &RoleAssignment) -> bool {
    if !assignment.roles.iter().any(|held| held == role.as_str()) {
        return false;
    }
    required_capabilities
        .iter()
        .all(|required| assignment.capabilities.iter().any(|held| held == required.as_str()))
}
