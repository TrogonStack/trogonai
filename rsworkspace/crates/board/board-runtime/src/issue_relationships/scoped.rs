use std::{collections::BTreeMap, future::Future};

use anyhow::{Result, ensure};
use board_domain::{
    issue::{Issue, IssueChange, IssueStatus},
    issue_relationships::{
        IssueGraph, IssueRelationships, Progress, RelationshipAction, RelationshipError, RelationshipEvent,
    },
};
use trogon_decider::Evolve;

use super::journal::map_references;
use crate::{
    InvalidRequest, Store,
    access::{AccessError, Caller},
    board_id,
};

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

impl Store {
    async fn relationship_issue(
        &self,
        local: &str,
        callers: &impl BoardCallers,
        reference: &str,
        edit: bool,
    ) -> Result<String> {
        let reference = IssueRef::parse(local, reference)?;
        let caller = callers.caller(reference.board).await?.ok_or(AccessError::Denied)?;
        let id = if edit {
            self.editable_issue(reference.board, &caller, reference.id).await?.id
        } else {
            self.readable_issue_id(reference.board, &caller, reference.id).await?
        };
        Ok(IssueRef {
            board: reference.board,
            id: &id,
        }
        .qualified())
    }

    async fn scoped_change_event(
        &self,
        local: &str,
        callers: &impl BoardCallers,
        source: &str,
        graph: &IssueGraph,
        action: RelationshipAction,
    ) -> Result<RelationshipEvent> {
        use RelationshipAction as A;
        use RelationshipEvent as E;
        let edit = |id| self.relationship_issue(local, callers, id, true);
        let anchor = async |before: Option<String>| match before {
            Some(id) => Ok::<_, anyhow::Error>(Some(self.relationship_issue(local, callers, &id, false).await?)),
            None => Ok(None),
        };
        Ok(match action {
            A::SetParent { parent, before } => {
                let parent = edit(&parent).await?;
                let previous_parent = graph.parent(source).map(str::to_owned);
                if let Some(previous) = &previous_parent
                    && previous != &parent
                {
                    self.relationship_issue(local, callers, previous, true).await?;
                }
                E::ChildPlaced {
                    child: source.into(),
                    parent,
                    before: anchor(before).await?,
                    previous_parent,
                }
            }
            A::ReorderChild { child, before } => E::ChildPlaced {
                child: edit(&child).await?,
                parent: source.into(),
                before: anchor(before).await?,
                previous_parent: Some(source.into()),
            },
            A::RemoveParent => {
                let parent = graph.parent(source).ok_or(RelationshipError::Missing)?;
                E::ChildRemoved {
                    child: source.into(),
                    parent: edit(parent).await?,
                }
            }
            A::AddBlockedBy { blocker } => E::DependencyAdded {
                blocked: source.into(),
                blocker: edit(&blocker).await?,
            },
            A::RemoveBlockedBy { blocker } => E::DependencyRemoved {
                blocked: source.into(),
                blocker: edit(&blocker).await?,
            },
            A::AddBlocks { blocked } => E::DependencyAdded {
                blocked: edit(&blocked).await?,
                blocker: source.into(),
            },
            A::RemoveBlocks { blocked } => E::DependencyRemoved {
                blocked: edit(&blocked).await?,
                blocker: source.into(),
            },
            A::AddRelated { issue_id } => E::RelatedAdded {
                issue: source.into(),
                other: edit(&issue_id).await?,
            },
            A::RemoveRelated { issue_id } => E::RelatedRemoved {
                issue: source.into(),
                other: edit(&issue_id).await?,
            },
            A::MarkDuplicate { .. } | A::UnmarkDuplicate => {
                return Err(InvalidRequest("duplicate requires issue ledger").into());
            }
        })
    }

    pub async fn change_scoped_relationship(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        id: &str,
        action: RelationshipAction,
    ) -> Result<IssueRelationships> {
        Box::pin(self.apply_scoped_relationship(board, callers, id, action)).await
    }

    async fn apply_scoped_relationship(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        id: &str,
        action: RelationshipAction,
    ) -> Result<IssueRelationships> {
        if matches!(
            action,
            RelationshipAction::MarkDuplicate { .. } | RelationshipAction::UnmarkDuplicate
        ) {
            let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            let issue = self.editable_issue(board, &caller, id).await?;
            let status = match action {
                RelationshipAction::MarkDuplicate { canonical } => IssueStatus::Duplicate { canonical },
                _ => {
                    ensure!(
                        matches!(issue.data.status, IssueStatus::Duplicate { .. }),
                        RelationshipError::Missing
                    );
                    IssueStatus::Backlog
                }
            };
            Box::pin(self.update_scoped_issue(
                board,
                callers,
                &issue.id,
                Some(issue.revision),
                vec![IssueChange::Status(status)],
                None,
            ))
            .await?;
            return self.scoped_relationships(board, callers, &issue.id).await;
        }
        for _ in 0..8 {
            let head = self.stream.get_info().await?.state.last_sequence;
            let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            let source = self.editable_issue(board, &caller, id).await?;
            let graph = self.tenant_graph(head).await?;
            let source_key = IssueRef { board, id: &source.id }.qualified();
            let mut event =
                Box::pin(self.scoped_change_event(board, callers, &source_key, &graph, action.clone())).await?;
            graph.evolve(&event)?;
            map_references(&mut event, |id| Ok(IssueRef::parse(board, id)?.relative(board)))?;
            if self
                .append_board_event_at(
                    head,
                    format!("board.v1.events.{board}.issue_relationships.relationships"),
                    event.kind(),
                    &caller.actor(),
                    serde_json::to_vec(&event)?,
                )
                .await?
            {
                return self.scoped_relationships(board, callers, id).await;
            }
        }
        Err(RelationshipError::ParentChanged.into())
    }

    pub async fn scoped_relationships(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        id: &str,
    ) -> Result<IssueRelationships> {
        Box::pin(self.read_scoped_relationships(board, callers, id)).await
    }

    async fn read_scoped_relationships(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        id: &str,
    ) -> Result<IssueRelationships> {
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let issue = self.get_issue(board, &caller, id).await?;
        let source = IssueRef { board, id: &issue.id }.qualified();
        let head = self.stream.get_info().await?.state.last_sequence;
        let mut result = self.tenant_graph(head).await?.relationships(&source);
        let duplicates = self.duplicate_links(head).await?;
        result.duplicate_of = duplicates.get(&source).cloned();
        result.duplicates = duplicates
            .into_iter()
            .filter_map(|(id, canonical)| (canonical == source).then_some(id))
            .collect();
        let ids = result
            .duplicate_of
            .iter()
            .chain(&result.duplicates)
            .chain(&result.parent)
            .chain(&result.children)
            .chain(&result.blocks)
            .chain(&result.blocked_by)
            .chain(&result.related);
        let mut boards = BTreeMap::<&str, Vec<&str>>::new();
        for id in ids {
            let coordinate = IssueRef::parse(board, id)?;
            boards.entry(coordinate.board).or_default().push(coordinate.id);
        }
        let mut visible = BTreeMap::<String, Issue>::new();
        for (target, ids) in boards {
            if let Some(caller) = callers.caller(target).await? {
                for issue in self.visible_relationship_issues(target, &caller, &ids).await? {
                    visible.insert(
                        IssueRef {
                            board: target,
                            id: &issue.id,
                        }
                        .qualified(),
                        issue,
                    );
                }
            }
        }
        let lookup = |id: &String| -> Option<String> {
            visible.get(id)?;
            Some(IssueRef::parse(board, id).ok()?.relative(board))
        };
        result.issue_id = issue.id.clone();
        for id in result.parent.iter().chain(&result.children) {
            if let Some(issue) = visible.get(id) {
                let at = IssueRef::parse(board, id)?;
                result.hierarchy_issues.insert(
                    at.relative(board),
                    board_domain::issue_relationships::HierarchyIssue {
                        board_id: at.board.to_owned(),
                        issue_id: issue.id.clone(),
                        number: issue.number,
                        title: issue.data.title.clone(),
                        closed: !issue.is_open(),
                    },
                );
            }
        }
        result.parent = result.parent.as_ref().and_then(lookup);
        let completed = result
            .children
            .iter()
            .filter(|id| visible.get(*id).is_some_and(|i| !i.is_open()))
            .count() as u32;
        for ids in [
            &mut result.children,
            &mut result.blocks,
            &mut result.blocked_by,
            &mut result.related,
        ] {
            *ids = ids.iter().filter_map(lookup).collect();
        }
        result.duplicate_of = result.duplicate_of.as_ref().and_then(lookup);
        result.duplicates = result.duplicates.iter().filter_map(lookup).collect();
        let total = result.children.len() as u32;
        result.progress = Progress {
            total,
            completed,
            percent_completed: (completed * 100).checked_div(total).unwrap_or(0),
        };
        Ok(result)
    }
}
