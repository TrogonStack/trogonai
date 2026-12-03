mod journal;
mod scoped;

pub(crate) use journal::map_references;
pub use scoped::BoardCallers;
pub(crate) use scoped::{IssueRef, OneBoard};

use crate::{Store, access::Caller};
use anyhow::Result;
use board_domain::issue_relationships::{IssueRelationships, RelationshipAction};

impl Store {
    pub async fn issue_relationships(&self, board: &str, caller: &Caller, id: &str) -> Result<IssueRelationships> {
        Box::pin(self.scoped_relationships(board, &OneBoard { board, caller }, id)).await
    }

    pub async fn mutate_issue_relationship(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        action: RelationshipAction,
    ) -> Result<IssueRelationships> {
        Box::pin(self.change_scoped_relationship(board, &OneBoard { board, caller }, id, action)).await
    }
}
