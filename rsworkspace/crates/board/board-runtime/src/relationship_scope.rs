use board_domain::issue_relationships::RelationshipEvent;
use board_domain::issue_relationships::RelationshipEvent::*;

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
    let (left, right) = match event {
        Relocated { previous, current } => (previous, current),
        RelatedAdded { issue, other } | RelatedRemoved { issue, other } => (issue, other),
        ChildPlaced {
            child,
            parent,
            before,
            previous_parent,
        } => {
            for id in before.iter_mut().chain(previous_parent.iter_mut()) {
                *id = convert(id)?;
            }
            (child, parent)
        }
        ChildRemoved { child, parent } => (child, parent),
        DependencyAdded { blocked, blocker } | DependencyRemoved { blocked, blocker } => (blocked, blocker),
    };
    *left = convert(left)?;
    *right = convert(right)?;
    Ok(())
}
