//! Per-sender-Agent outstanding private role delegation accounting.
//!
//! Brand-new role sends call this under claim admission, before exclusive
//! preparation. Unsettled private-role outbox rows and unaccepted pending
//! requests share one Agent-wide ceiling. Settlement frees an accepted outbox
//! slot; durable `Expired` or `Accepted` frees a queue-only slot (`Accepted`
//! then counts only through an unsettled outbox, with outbox winning on
//! recovery).
use super::super::directory::Binding;
use super::{Code, Error, Host, ServiceFault, fault, service_fault};

impl Host {
    /// Reject a brand-new private role send when this Agent already holds
    /// `maximum` outstanding delegations across authorized Team Sessions.
    ///
    /// The caller must hold `coordination.admission` and must not yet hold
    /// exclusive `preparation` write.
    pub(super) async fn check_delegations(&self, sender: &Binding, maximum: u64) -> Result<(), ServiceFault> {
        let directory = self.directory(Some(&sender.team)).await.map_err(fault)?;
        let current = directory
            .target(sender.identity.peer_id().as_str())
            .ok_or_else(|| fault(Error::Denied))?;
        if &current.binding != sender {
            return Err(fault(Error::Denied));
        }

        let outstanding = self
            .outstanding_delegations(&sender.team, &sender.agent, &directory)
            .await
            .map_err(fault)?;
        if outstanding >= maximum {
            return Err(service_fault(
                Code::RESOURCE_EXHAUSTED,
                "private delegation capacity reached",
            ));
        }
        Ok(())
    }
}
