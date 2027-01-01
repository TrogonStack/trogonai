use std::num::NonZeroU64;

use anyhow::Result;
use board_domain::issue_relationships::{RelationshipCommand, RelationshipError};
use trogon_decider_runtime::{AdmissionError, CommandError, DecisionError, Headers, StoreError, StreamPosition};

use super::FeedError;
use crate::Store;

/// How a relationship command guarded by a feed cursor ended.
pub(crate) enum Guarded {
    Committed,
    /// The relationship feed moved since the cursor, so the caller gathers again.
    Moved,
    Rejected(RelationshipError),
}

impl Store {
    /// Runs a relationship command guarded by the tenant relationship cursor its inputs were gathered at.
    ///
    /// A cursor of 0 requires the relationship feed to still be empty.
    pub(crate) async fn commit_relationship_at(
        &self,
        board: &str,
        actor: &str,
        command: &RelationshipCommand,
        cursor: u64,
    ) -> Result<Guarded> {
        let feed = self.relationship_feed(board);
        let headers = Headers::from_entries([("actor", actor)])?;
        let runtime = feed.runtime();
        let execution = runtime.execute(command).with_headers(headers);
        let execution = match NonZeroU64::new(cursor) {
            Some(at) => execution.with_expected_revision(StreamPosition::new(at)),
            None => execution.expect_empty_stream(),
        };
        match execution.await {
            Ok(_) => Ok(Guarded::Committed),
            Err(
                CommandError::Store(StoreError::Append(FeedError::Conflict))
                | CommandError::Admission(AdmissionError::PreconditionConflict(_)),
            ) => Ok(Guarded::Moved),
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Ok(Guarded::Rejected(error)),
            Err(error) => Err(error.into()),
        }
    }
}
