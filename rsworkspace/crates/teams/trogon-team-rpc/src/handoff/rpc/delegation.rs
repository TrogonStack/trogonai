//! Per-sender-Agent outstanding private role delegation accounting.
//!
//! Brand-new role sends call this under claim admission, before exclusive
//! preparation. Unsettled private-role outbox rows and unaccepted pending
//! requests share one Agent-wide ceiling. Settlement frees an accepted outbox
//! slot; durable `Expired` or `Accepted` frees a queue-only slot (`Accepted`
//! then counts only through an unsettled outbox, with outbox winning on
//! recovery).
use std::collections::BTreeSet;

use super::super::constants::PENDING_SCAN_LIMIT;
use super::super::directory::Binding;
use super::{Code, Error, Host, ServiceFault, fault, service_fault};

impl Host {
    /// Reject a brand-new private role send when this Agent already holds
    /// `maximum` outstanding delegations across authorized Team Sessions.
    ///
    /// The caller must hold `coordination.admission` and must not yet hold
    /// exclusive `preparation` write.
    pub(super) async fn check_delegations(&self, sender: &Binding, maximum: u64) -> Result<(), ServiceFault> {
        let coordination = self.coordination.as_ref().ok_or_else(|| fault(Error::Denied))?;
        let directory = self.directory(Some(&sender.team)).await.map_err(fault)?;
        let current = directory
            .target(sender.identity.peer_id().as_str())
            .ok_or_else(|| fault(Error::Denied))?;
        if &current.binding != sender {
            return Err(fault(Error::Denied));
        }

        let keys = coordination
            .pending
            .pending_for_agent(&self.project.value, &sender.team, &sender.agent, PENDING_SCAN_LIMIT)
            .await
            .map_err(|_| fault(Error::Unavailable))?;
        // Sender append precedes the final queue write. After a crash even
        // a settled outbox row may still have a Pending queue entry.
        let mut pending = keys
            .iter()
            .map(|key| (key.sender_peer_id.as_str(), key.request_id.as_str()))
            .collect::<BTreeSet<_>>();
        let mut unsettled = 0_u64;
        for member in &directory.0 {
            if member.binding.agent != sender.agent {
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
                    .ok_or_else(|| fault(Error::InvalidHistory))?;
                pending.remove(&(member.id().as_str(), key));
                if !entry.settlement.is_set() {
                    unsettled = unsettled.checked_add(1).ok_or_else(|| fault(Error::InvalidHistory))?;
                }
            }
        }
        let queued = u64::try_from(pending.len()).map_err(|_| fault(Error::InvalidHistory))?;
        if unsettled.saturating_add(queued) >= maximum {
            return Err(service_fault(
                Code::RESOURCE_EXHAUSTED,
                "private delegation capacity reached",
            ));
        }
        Ok(())
    }
}
