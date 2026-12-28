//! Bind the cycle's stable forward key to both sides of the implementation
//! exchange. Only the host can compare the Agents behind different Sessions.
use super::{Binding, Code, Directory, Error, ServiceFault, fault, service_fault};

pub(super) const PREFIX: &str = "cycle-review-";

impl Directory {
    pub(in crate::handoff) fn review_author(
        &self,
        lead: &Binding,
        key: &str,
    ) -> Result<Option<&Binding>, ServiceFault> {
        let Some(id) = key.strip_prefix(PREFIX) else {
            return Ok(None);
        };
        let invalid = || service_fault(Code::INVALID_ARGUMENT, "invalid review receipt");
        let lead_id = lead.identity.peer_id().as_str();
        let state = self
            .target(lead_id)
            .ok_or_else(|| fault(Error::Denied))?
            .history
            .state();
        let intake = state
            .inbox
            .iter()
            .find(|entry| {
                entry.message.message_id.as_deref() == Some(id)
                    && entry.message.recipient_peer_id.as_deref() == Some(lead_id)
                    && entry.disposition.batch_id.is_some()
            })
            .ok_or_else(invalid)?;
        let reply = &intake.message;
        let parent = reply.reply_to_message_id.as_deref().ok_or_else(invalid)?;
        let author = reply
            .sender_peer_id
            .as_deref()
            .and_then(|peer| self.target(peer))
            .ok_or_else(|| fault(Error::Denied))?;
        let reply_key = format!("managed-reply-{parent}");
        if author.binding.agent == lead.agent
            || !state
                .batches
                .iter()
                .any(|batch| batch.batch_id == intake.disposition.batch_id && batch.message_ids == [id])
            || !state.outbox.iter().any(|original| {
                original.message.message_id.as_deref() == Some(parent)
                    && original.message.recipient_peer_id == reply.sender_peer_id
                    && original.message.reply_to_message_id.is_none()
                    && !original.private_role.is_set()
            })
            || !author
                .history
                .state()
                .outbox
                .iter()
                .any(|entry| entry.idempotency_key.as_deref() == Some(reply_key.as_str()) && entry.message == *reply)
            || author.delivery_status(parent) != "acknowledged"
        {
            return Err(invalid());
        }
        Ok(Some(&author.binding))
    }

    // Revalidate the binding after selection and on retries of prior sends.
    pub(super) fn check_reviewer(
        &self,
        lead: &Binding,
        key: &str,
        prior: Option<&Binding>,
        reviewer: &str,
    ) -> Result<(), ServiceFault> {
        if let Some(author) = self.review_author(lead, key)? {
            let member = self.target(reviewer).ok_or_else(|| fault(Error::Denied))?;
            if prior != Some(author) || member.binding.agent == author.agent || member.binding.agent == lead.agent {
                return Err(fault(Error::Denied));
            }
        }
        Ok(())
    }
}
