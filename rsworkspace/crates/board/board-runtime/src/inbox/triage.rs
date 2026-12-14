//! Triage review requests projected into a caller's durable inbox.
//!
//! Triage remains the single source of truth for routing and disposition. The
//! inbox stores only personal attention facts, so every synchronization starts
//! from the caller-visible triage queue and retracts only reasons that this
//! connector owns.

use super::{PendingReviewRequest, owner};
use crate::{Store, access::Caller};
use anyhow::Result;
use board_domain::inbox::{InboxReasonKind, InboxState};
use std::collections::BTreeMap;

const TRIAGE_REVIEW_SOURCE_PREFIX: &str = "triage:";

fn triage_review_source_id(entry_id: &str) -> String {
    format!("{TRIAGE_REVIEW_SOURCE_PREFIX}{entry_id}")
}

fn active_reviews(state: InboxState) -> BTreeMap<(String, String), u64> {
    let mut reviews = BTreeMap::new();
    for (issue_id, item) in state.items {
        for reason in item.reasons.into_values() {
            if reason.kind == InboxReasonKind::ReviewRequest
                && reason.source_id.starts_with(TRIAGE_REVIEW_SOURCE_PREFIX)
            {
                let revision = item.review_revisions.get(&reason.source_id).copied().unwrap_or(0);
                reviews.insert((issue_id.clone(), reason.source_id), revision);
            }
        }
    }
    reviews
}

impl Store {
    /// Materialize the caller's current triage review requests in their inbox.
    ///
    /// The caller-visible triage queue is authoritative. Reassignment,
    /// disposition, shared snooze, and loss of review or issue access remove
    /// only the triage-owned review reason. Personal read, dismiss, snooze,
    /// and reminder state is never written back to triage.
    pub async fn sync_triage_review_requests(&self, board: &str, caller: &Caller) -> Result<()> {
        let recipient = owner(caller);
        // Capture retraction candidates before reading the queue. A concurrent
        // sync may publish a newer assignment while this one is in flight.
        let mut stale = active_reviews(self.inbox_state(board, &recipient).await?);
        let requests = self.pending_review_requests(board, caller).await?;
        for request in requests {
            if request.recipient != recipient.actor {
                continue;
            }
            let source_id = triage_review_source_id(&request.triage_entry_id);
            stale.remove(&(request.issue_id.clone(), source_id.clone()));
            self.record_pending_review_request(PendingReviewRequest {
                board: board.to_owned(),
                issue_id: request.issue_id,
                recipient: recipient.clone(),
                source_id,
                revision: request.revision,
                requested_by: request.requested_by,
                preview: request.preview,
            })
            .await?;
        }
        for ((issue_id, source_id), revision) in stale {
            self.retract_pending_review_request(board, &recipient, &issue_id, &source_id, revision)
                .await?;
        }
        Ok(())
    }
}
