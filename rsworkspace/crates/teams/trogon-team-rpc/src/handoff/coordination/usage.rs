//! Work and delegation accounting. A slow or incomplete advisory
//! scan cannot block admission or turn missing data into zero usage.

use std::collections::BTreeSet;

use tokio::time::{Duration, Instant, timeout_at};
use trogon_team_nats::{RoleAssignment, WorkLimits, work::WorkReservations};
use trogon_team_service::{TeamCaller, TeamServiceError as Error};
use trogonai_proto::teams::{TeamScope, TeamWorkUsage};

use super::super::{
    constants::{PENDING_SCAN_LIMIT, RESERVATION_SCAN_LIMIT},
    directory::Directory,
};
use super::{Coordination, Host, now_ms, work};

pub(super) struct Observation {
    pub(super) agent_units: u64,
    pub(super) usage: Option<TeamWorkUsage>,
}

impl Host {
    pub(super) async fn observe_work(
        &self,
        owner: &Coordination,
        caller: &TeamCaller,
        scope: &TeamScope,
        grant: &RoleAssignment,
        observed_at: u64,
    ) -> Option<Observation> {
        let _guard = owner.reservation_observation.try_lock().ok()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let Some(limits) = &owner.limits else {
            let agent_units = timeout_at(deadline, work::reserved_budget(&owner.tasks, grant, observed_at))
                .await
                .ok()?
                .ok()?;
            return Some(Observation {
                agent_units,
                usage: None,
            });
        };

        // One replay supplies both totals. Keep the Agent observation even
        // if the optional policy or Peer scan fails or runs out of time.
        let totals = timeout_at(
            deadline,
            owner.tasks.reservations(grant, observed_at, RESERVATION_SCAN_LIMIT),
        )
        .await
        .ok()?
        .ok()?;
        let usage = timeout_at(deadline, self.team_usage(caller, scope, grant, limits, totals))
            .await
            .ok()
            .flatten();
        Some(Observation {
            agent_units: totals.agent_units,
            usage,
        })
    }

    async fn team_usage(
        &self,
        caller: &TeamCaller,
        scope: &TeamScope,
        grant: &RoleAssignment,
        limits: &WorkLimits,
        totals: WorkReservations,
    ) -> Option<TeamWorkUsage> {
        self.admin(caller, scope).await.ok()?;
        let team = &grant.team_id;
        let policy = limits.resolve(team, now_ms().ok()?).await.ok()?;
        let directory = self.directory(Some(team)).await.ok()?;
        let outstanding = self
            .outstanding_delegations(team, &grant.agent_id, &directory)
            .await
            .ok()?;
        self.admin(caller, scope).await.ok()?;
        if limits.resolve(team, now_ms().ok()?).await.ok()? != policy {
            return None;
        }
        let direct = policy
            .direct_messages_per_agent
            .filter(|_| self.coordination.as_ref().is_some_and(|owner| owner.direct_limits))
            .and_then(|limit| {
                directory
                    .outstanding_direct_messages(team, &grant.agent_id)
                    .ok()
                    .map(|count| (count, limit))
            });
        let handoffs = policy
            .active_handoffs_per_agent
            .filter(|_| self.coordination.as_ref().is_some_and(|owner| owner.handoff_limits))
            .and_then(|limit| {
                directory
                    .active_handoffs(team, &grant.agent_id)
                    .ok()
                    .map(|count| (count, limit))
            });
        Some(TeamWorkUsage {
            policy_revision: Some(policy.revision),
            expires_at_ms: Some(policy.expires_at),
            reserved_units: Some(totals.team_units),
            unit_limit: Some(policy.team_units),
            active_claims: Some(totals.team_claims),
            claim_limit: Some(policy.team_claims),
            completed_units: Some(totals.completed_units),
            cumulative_limit: Some(policy.cumulative_units),
            outstanding_delegations: Some(outstanding),
            delegation_limit: Some(policy.delegations_per_agent),
            outstanding_direct_messages: direct.map(|(count, _)| count),
            direct_message_limit: direct.map(|(_, limit)| limit),
            active_handoffs: handoffs.map(|(count, _)| count),
            active_handoff_limit: handoffs.map(|(_, limit)| limit),
        })
    }

    // The signed operator view uses the same deduplication as admission.
    // Count all authorized Sessions, independent of direct routing visibility.
    pub(in crate::handoff) async fn outstanding_delegations(
        &self,
        team: &str,
        agent: &str,
        directory: &Directory,
    ) -> Result<u64, Error> {
        let coordination = self.coordination.as_ref().ok_or(Error::Denied)?;
        let keys = coordination
            .pending
            .pending_for_agent(&self.project.value, team, agent, PENDING_SCAN_LIMIT)
            .await
            .map_err(|_| Error::Unavailable)?;
        // Sender append precedes the final queue write. After a crash even
        // a settled outbox row may still have a Pending queue entry.
        let mut pending = keys
            .iter()
            .map(|key| (key.sender_peer_id.as_str(), key.request_id.as_str()))
            .collect::<BTreeSet<_>>();
        let mut unsettled = 0_u64;
        for member in &directory.0 {
            if member.binding.team != team || member.binding.agent != agent {
                continue;
            }
            for entry in &member.history.state().outbox {
                if !entry.private_role.is_set() {
                    continue;
                }
                let key = entry
                    .idempotency_key
                    .as_deref()
                    .filter(|k| !k.is_empty())
                    .ok_or(Error::InvalidHistory)?;
                pending.remove(&(member.id().as_str(), key));
                if !entry.settlement.is_set() {
                    unsettled = unsettled.checked_add(1).ok_or(Error::InvalidHistory)?;
                }
            }
        }
        let queued = u64::try_from(pending.len()).map_err(|_| Error::InvalidHistory)?;
        unsettled.checked_add(queued).ok_or(Error::InvalidHistory)
    }
}
