mod scoped;

pub use crate::relationship_scope::BoardCallers;
pub(crate) use crate::relationship_scope::map_references;
pub(crate) use crate::relationship_scope::{IssueRef, OneBoard};

use crate::{Store, access::Caller};
use anyhow::Result;
use board_domain::issue_relationships::{IssueGraph, RelationshipEvent};
use trogon_decider::{EventDecode, Evolve};
mod constants;
use board_domain::issue_relationships::{IssueRelationships, RelationshipAction};
use constants::{FILTER, SNAPSHOT};

impl Store {
    pub(crate) async fn tenant_graph(&self, head: u64) -> Result<IssueGraph> {
        self.tenant_projection(head, FILTER, SNAPSHOT, |graph: IssueGraph, board, envelope| {
            if let Some(mut change) = RelationshipEvent::decode(envelope)?.into_decoded() {
                map_references(&mut change, |id| Ok(IssueRef::parse(board, id)?.qualified()))?;
                Ok(graph.evolve(&change)?)
            } else {
                Ok(graph)
            }
        })
        .await
    }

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
