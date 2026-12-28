//! Project only verified relationships among the retained page's visible entries.
//! No key, body, or reference to an off-page message leaves this module.
use super::{Directory, HandoffActivity, Member, OutboxEntry};

pub(super) struct Row<'a> {
    pub entry: HandoffActivity,
    pub sender: &'a Member,
    pub recipient: &'a Member,
    pub outbox: &'a OutboxEntry,
    pub evidence: Option<String>,
}

impl Row<'_> {
    fn request_key(&self) -> Option<&str> {
        if self.entry.reply_to.is_some() {
            return None;
        }
        self.outbox.idempotency_key.as_deref()
    }

    pub(super) fn managed_reply_to(&self, request: &Self) -> bool {
        let Some(parent) = request.entry.handoff_id.as_deref() else {
            return false;
        };
        self.entry.reply_to.as_deref() == Some(parent)
            && self.sender.id() == request.recipient.id()
            && self.recipient.id() == request.sender.id()
            && self
                .outbox
                .idempotency_key
                .as_deref()
                .and_then(|key| key.strip_prefix("managed-reply-"))
                == Some(parent)
    }
}

pub(super) fn link(rows: &mut [Row<'_>], directory: &Directory) {
    for index in 0..rows.len() {
        let review = &rows[index];
        if !review.outbox.private_role.is_set() {
            continue;
        }
        let Some(key) = review.request_key() else { continue };
        let Ok(Some(author)) = directory.review_author(&review.sender.binding, key) else {
            continue;
        };
        if review.recipient.binding.agent == author.agent
            || review.recipient.binding.agent == review.sender.binding.agent
        {
            continue;
        }
        let Some(implementation) = rows.iter().find(|row| {
            row.entry.handoff_id.as_deref() == key.strip_prefix(super::super::constants::REVIEW_PREFIX)
                && row.recipient.id() == review.sender.id()
                && &row.sender.binding == author
        }) else {
            continue;
        };
        let prior = implementation.entry.handoff_id.clone();
        // A revision must return to the original Session and follow the
        // completed review's exact result, even if other replies are visible.
        let revision = review.evidence.as_deref().and_then(|id| {
            let feedback = rows.iter().find(|row| {
                row.entry.handoff_id.as_deref() == Some(id)
                    && row.managed_reply_to(review)
                    && matches!(row.entry.status.as_deref(), Some("prepared" | "acknowledged"))
            })?;
            let next = rows.iter().position(|row| {
                row.request_key().and_then(|key| key.strip_prefix("cycle-revise-")) == Some(id)
                    && row.sender.id() == review.sender.id()
                    && row.recipient.id() == implementation.sender.id()
                    && !row.outbox.private_role.is_set()
            })?;
            Some((next, feedback.entry.handoff_id.clone()))
        });
        rows[index].entry.forwarded_from = prior;
        if let Some((next, reply_id)) = revision {
            rows[next].entry.forwarded_from = reply_id;
        }
    }
}
