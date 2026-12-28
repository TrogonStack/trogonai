//! Choose one idle private role worker Peer for an unaddressed private send.
//!
//! The caller holds admission during selection and supplies a
//! route-filtered [`Directory`]. This module only reads durable state. It never
//! prepares content, appends events or reveals which peers were considered.

use trogon_peer::{PeerId, PeerState, PrivateRoleTarget};
use trogon_team_nats::RoleAssignment;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::peers::v1alpha1::AttachmentRef;
use trogonai_proto::{
    convert::datetime_from_timestamp,
    peers::v1alpha1::{AttachmentStatus, DeliveryCapability, PeerAvailability},
};

use super::super::{
    directory::{Binding, Directory, Member},
    work,
};
use super::{Host, now_ms};

/// Pure facts the host already extracted from one Peer history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Willingness<'a> {
    role_id: Option<&'a str>,
    max_budget: Option<u64>,
}

/// Busy signals that reject an otherwise matching private worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Congestion {
    unacknowledged_batch: bool,
    pending_inbox: bool,
    unsettled_delivery: bool,
}

impl Congestion {
    fn blocks(self) -> bool {
        self.unacknowledged_batch || self.pending_inbox || self.unsettled_delivery
    }
}

/// Exact advertised role and enough advertised budget for this private send.
fn willingness_matches(willingness: Willingness<'_>, role: &str, budget: u64) -> bool {
    willingness.role_id == Some(role) && willingness.max_budget.is_some_and(|max| max >= budget)
}

/// Grant holds the requested role and every required capability.
fn grant_covers(roles: &[String], held_capabilities: &[String], role: &str, required: &[String]) -> bool {
    roles.iter().any(|held| held == role)
        && required
            .iter()
            .all(|need| held_capabilities.iter().any(|held| held == need))
}

pub(in crate::handoff) struct Selection<'a> {
    pub(in crate::handoff) id: PeerId,
    binding: &'a Binding,
    attachment: &'a AttachmentRef,
    grant: RoleAssignment,
}

impl Selection<'_> {
    // Admission prevents competing reservations. Recheck the exact lease,
    // binding and grant under exclusive preparation before accepting the send.
    pub(in crate::handoff) async fn recheck(
        &self,
        owner: &super::Coordination,
        directory: &Directory,
        target: &PrivateRoleTarget,
    ) -> Result<(), Error> {
        let current = directory.target(self.id.as_str()).ok_or(Error::Denied)?;
        if &current.binding != self.binding
            || current.history.state().attachment.attachment_ref.as_option() != Some(self.attachment)
            || owner
                .roles
                .resolve(&self.binding.team, &self.binding.agent, now_ms()?)
                .await?
                != self.grant
            || !available(current, directory, target)?
        {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

impl Host {
    pub(in crate::handoff) async fn select_private_recipient<'a>(
        &self,
        sender: &Binding,
        directory: &'a Directory,
        target: &PrivateRoleTarget,
    ) -> Result<Selection<'a>, Error> {
        let owner = self.coordination.as_ref().ok_or(Error::NotFound)?;
        let mut candidates: Vec<_> = directory
            .0
            .iter()
            .filter(|member| {
                member.binding.collaboration == sender.collaboration
                    && member.binding.team == sender.team
                    && member.binding.agent != sender.agent
            })
            .collect();
        candidates.sort_unstable_by_key(|candidate| candidate.id().as_str());
        for member in candidates {
            if !available(member, directory, target)? {
                continue;
            }
            let grant = match owner
                .roles
                .resolve(&member.binding.team, &member.binding.agent, now_ms()?)
                .await
            {
                Ok(grant) => grant,
                Err(Error::Denied | Error::NotFound | Error::AgentUnavailable) => continue,
                Err(error) => return Err(error),
            };
            if grant.agent_revision != member.binding.revision
                || !grant_covers(
                    &grant.roles,
                    &grant.capabilities,
                    target.role_id(),
                    target.required_capabilities(),
                )
            {
                continue;
            }
            let reserved = work::reserved_budget(&owner.tasks, &grant, now_ms()?).await?;
            if grant.claim_capacity.saturating_sub(reserved) >= target.budget() {
                return Ok(Selection {
                    id: member.id().clone(),
                    binding: &member.binding,
                    attachment: member
                        .history
                        .state()
                        .attachment
                        .attachment_ref
                        .as_option()
                        .ok_or(Error::InvalidHistory)?,
                    grant,
                });
            }
        }
        Err(Error::NotFound)
    }
}

fn available(member: &Member, directory: &Directory, target: &PrivateRoleTarget) -> Result<bool, Error> {
    let now = chrono::Utc::now();
    let state = member.history.state();
    let willingness = Willingness {
        role_id: state.private_role_id.as_deref(),
        max_budget: state.private_max_budget,
    };
    if !live_ready_private_worker(state, now)? || !willingness_matches(willingness, target.role_id(), target.budget()) {
        return Ok(false);
    }
    let congestion = Congestion {
        unacknowledged_batch: state.batches.iter().any(|batch| !batch.acknowledged_at.is_set()),
        pending_inbox: member
            .history
            .inbox()
            .any(|record| !record.entry().disposition.is_set() && now < record.expires_at()),
        unsettled_delivery: unsettled_delivery_targets(directory, member.id().as_str())?,
    };
    Ok(!congestion.blocks())
}

fn live_ready_private_worker(state: &PeerState, now: chrono::DateTime<chrono::Utc>) -> Result<bool, Error> {
    if state.attachment.status.and_then(|value| value.as_known()) != Some(AttachmentStatus::ATTACHMENT_STATUS_ATTACHED)
    {
        return Ok(false);
    }
    let expiry = datetime_from_timestamp(state.attachment.expires_at.as_option().ok_or(Error::InvalidHistory)?)
        .map_err(|_| Error::InvalidHistory)?;
    if expiry <= now {
        return Ok(false);
    }
    if state.availability.and_then(|value| value.as_known()) != Some(PeerAvailability::PEER_AVAILABILITY_READY) {
        return Ok(false);
    }
    if state.condition.is_some() {
        return Ok(false);
    }
    Ok(state.delivery_capability.and_then(|value| value.as_known())
        == Some(DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER))
}

fn unsettled_delivery_targets(directory: &Directory, recipient: &str) -> Result<bool, Error> {
    for sender in &directory.0 {
        for entry in &sender.history.state().outbox {
            if entry.settlement.is_set() {
                continue;
            }
            let target = entry
                .message
                .recipient_peer_id
                .as_deref()
                .ok_or(Error::InvalidHistory)?;
            if target == recipient {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
