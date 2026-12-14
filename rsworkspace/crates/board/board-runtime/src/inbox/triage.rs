//! Triage review requests projected into a caller's durable inbox.
//!
//! Triage remains the single source of truth for routing and disposition. The
//! inbox stores only personal attention facts, so every synchronization starts
//! from the caller-visible triage queue and retracts only reasons that this
//! connector owns.

use super::{PendingReviewRequest, owner};
use crate::{Store, access::Caller};
use anyhow::Result;
use board_domain::inbox::{InboxOwner, InboxReasonKind};
use std::collections::{BTreeMap, BTreeSet};

const TRIAGE_REVIEW_SOURCE_PREFIX: &str = "triage:";

fn triage_review_source_id(entry_id: &str) -> String {
    format!("{TRIAGE_REVIEW_SOURCE_PREFIX}{entry_id}")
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
        let requests = self.pending_review_requests(board, caller).await?;
        let mut active = BTreeSet::new();
        for request in requests {
            if request.recipient != recipient.actor {
                continue;
            }
            let source_id = triage_review_source_id(&request.triage_entry_id);
            active.insert((request.issue_id.clone(), source_id.clone()));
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
        self.retract_stale_triage_reviews(board, &recipient, &active).await
    }

    async fn retract_stale_triage_reviews(
        &self,
        board: &str,
        recipient: &InboxOwner,
        active: &BTreeSet<(String, String)>,
    ) -> Result<()> {
        let state = self.inbox_state(board, recipient).await?;
        for (issue_id, item) in &state.items {
            let mut known: BTreeMap<String, u64> = item.review_revisions.clone();
            for reason in item.reasons.values() {
                if reason.kind == InboxReasonKind::ReviewRequest
                    && reason.source_id.starts_with(TRIAGE_REVIEW_SOURCE_PREFIX)
                {
                    known.entry(reason.source_id.clone()).or_insert(0);
                }
            }
            for (source_id, revision) in known {
                if !source_id.starts_with(TRIAGE_REVIEW_SOURCE_PREFIX)
                    || active.contains(&(issue_id.clone(), source_id.clone()))
                {
                    continue;
                }
                self.retract_pending_review_request(board, recipient, issue_id, &source_id, revision)
                    .await?;
            }
        }
        Ok(())
    }
}
