use std::num::NonZeroU64;

use anyhow::Result;
use board_domain::issue_relationships::{RelationshipCommand, RelationshipError};
use trogon_decider::DecisionError;
use trogon_decider_runtime::{CommandError, Headers, StreamPosition};

use super::FeedError;
use crate::Store;
use crate::on_empty::OnEmpty;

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
    /// A cursor of 0 means the inputs were gathered from an empty feed, so the command runs under
    /// [`OnEmpty`] and conflicts with any relationship event.
    pub(crate) async fn commit_relationship_at(
        &self,
        board: &str,
        actor: &str,
        command: &RelationshipCommand,
        cursor: u64,
    ) -> Result<Guarded> {
        let feed = self.relationship_feed(board);
        let headers = Headers::from_entries([("actor", actor)])?;
        let expected = NonZeroU64::new(cursor).map(StreamPosition::new);
        match expected {
            Some(_) => settle(
                feed.command(command)
                    .with_headers(headers)
                    .with_expected_revision(expected)
                    .execute()
                    .await,
                Ok,
            ),
            None => settle(
                feed.command(&OnEmpty(command)).with_headers(headers).execute().await,
                |error| match error {
                    DecisionError::Decide(error) => Ok(error),
                    DecisionError::AlreadyTerminal(never) => match never {},
                    DecisionError::Evolve(error) => Err(error.into()),
                },
            ),
        }
    }
}

type FeedOutcome<T, D, EV, RS, RD, ET, EE, DE> = Result<T, CommandError<D, EV, RS, RD, FeedError, ET, EE, DE>>;

fn settle<T, D, EV, RS, RD, ET, EE, DE>(
    outcome: FeedOutcome<T, D, EV, RS, RD, ET, EE, DE>,
    rejected: impl FnOnce(D) -> Result<RelationshipError>,
) -> Result<Guarded>
where
    CommandError<D, EV, RS, RD, FeedError, ET, EE, DE>: std::error::Error + Send + Sync + 'static,
{
    match outcome {
        Ok(_) => Ok(Guarded::Committed),
        Err(CommandError::Append(FeedError::Conflict) | CommandError::PreconditionConflict(_)) => Ok(Guarded::Moved),
        Err(CommandError::Decide(error)) => Ok(Guarded::Rejected(rejected(error)?)),
        Err(error) => Err(error.into()),
    }
}
