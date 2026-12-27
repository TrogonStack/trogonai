use board_domain::issue_relationships::{RelationshipEvent, RelationshipEventCase::*};

use crate::{InvalidRequest, board_id, caller::Caller};
use anyhow::{Result, ensure};
use std::future::Future;

pub trait BoardCallers: Sync {
    fn caller(&self, board: &str) -> impl Future<Output = Result<Option<Caller>>> + Send;
}

pub(crate) struct OneBoard<'a> {
    pub(crate) board: &'a str,
    pub(crate) caller: &'a Caller,
}

impl BoardCallers for OneBoard<'_> {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok((board == self.board).then(|| self.caller.clone()))
    }
}

pub(crate) struct IssueRef<'a> {
    pub(crate) board: &'a str,
    pub(crate) id: &'a str,
}

impl<'a> IssueRef<'a> {
    pub(crate) fn parse(local: &'a str, input: &'a str) -> Result<Self> {
        let (board, id) = input.split_once('/').unwrap_or((local, input));
        board_id(board)?;
        ensure!(
            !id.is_empty() && !id.contains('/'),
            InvalidRequest("invalid issue reference")
        );
        Ok(Self { board, id })
    }
    pub(crate) fn qualified(&self) -> String {
        format!("{}/{}", self.board, self.id)
    }
    pub(crate) fn relative(&self, local: &str) -> String {
        if self.board == local {
            self.id.into()
        } else {
            self.qualified()
        }
    }
}

pub(crate) fn map_references(
    event: &mut RelationshipEvent,
    mut convert: impl FnMut(&str) -> Result<String>,
) -> Result<()> {
    let Some(event) = event.event.as_mut() else {
        anyhow::bail!("relationship event is missing its payload");
    };
    let (left, right) = match event {
        TransferDecided(_) => return Ok(()),

        Relocated(event) => (&mut event.previous_issue_id, &mut event.current_issue_id),
        RelatedAdded(event) => (&mut event.issue_id, &mut event.other_issue_id),
        RelatedRemoved(event) => (&mut event.issue_id, &mut event.other_issue_id),
        ChildPlaced(event) => {
            for id in event
                .before_issue_id
                .iter_mut()
                .chain(event.previous_parent_issue_id.iter_mut())
            {
                *id = convert(id)?;
            }
            (&mut event.child_issue_id, &mut event.parent_issue_id)
        }
        ChildRemoved(event) => (&mut event.child_issue_id, &mut event.parent_issue_id),
        DependencyAdded(event) => (&mut event.blocked_issue_id, &mut event.blocker_issue_id),
        DependencyRemoved(event) => (&mut event.blocked_issue_id, &mut event.blocker_issue_id),
    };
    *left = convert(left)?;
    *right = convert(right)?;
    Ok(())
}
