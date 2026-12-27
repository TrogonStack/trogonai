use RelationshipAction as A;
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use board_domain::{
    issue::{Issue, IssueChange, IssueStatus},
    issue_relationships::{
        IssueGraph, IssueRelationships, Progress, RelationshipAction, RelationshipCommand, RelationshipError,
        RelationshipEvent, RelationshipEventCase as E, v1,
    },
};
use trogon_decider::Evolve;

use crate::relationship_graph::Guarded;
use crate::{InvalidRequest, Store, access::AccessError};

use crate::relationship_scope::{BoardCallers, IssueRef};

fn event(case: E) -> RelationshipEvent {
    RelationshipEvent { event: Some(case) }
}

fn child_placed(
    child: String,
    parent: String,
    before: Option<String>,
    previous_parent: Option<String>,
) -> RelationshipEvent {
    event(E::ChildPlaced(Box::new(v1::ChildPlaced {
        child_issue_id: child,
        parent_issue_id: parent,
        before_issue_id: before,
        previous_parent_issue_id: previous_parent,
    })))
}

fn child_removed(child: String, parent: String) -> RelationshipEvent {
    event(E::ChildRemoved(Box::new(v1::ChildRemoved {
        child_issue_id: child,
        parent_issue_id: parent,
    })))
}

fn dependency_added(blocked: String, blocker: String) -> RelationshipEvent {
    event(E::DependencyAdded(Box::new(v1::DependencyAdded {
        blocked_issue_id: blocked,
        blocker_issue_id: blocker,
    })))
}

fn dependency_removed(blocked: String, blocker: String) -> RelationshipEvent {
    event(E::DependencyRemoved(Box::new(v1::DependencyRemoved {
        blocked_issue_id: blocked,
        blocker_issue_id: blocker,
    })))
}

fn related_added(issue: String, other: String) -> RelationshipEvent {
    event(E::RelatedAdded(Box::new(v1::RelatedAdded {
        issue_id: issue,
        other_issue_id: other,
    })))
}

fn related_removed(issue: String, other: String) -> RelationshipEvent {
    event(E::RelatedRemoved(Box::new(v1::RelatedRemoved {
        issue_id: issue,
        other_issue_id: other,
    })))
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
        let store = self.for_board(reference.board).await?;
        let id = if edit {
            store.editable_issue(reference.board, &caller, reference.id).await?.id
        } else {
            store.readable_issue_id(reference.board, &caller, reference.id).await?
        };
        Ok(IssueRef {
            board: reference.board,
            id: &id,
        }
        .qualified())
    }

    async fn require_removable_parent(&self, local: &str, callers: &impl BoardCallers, parent: &str) -> Result<()> {
        let at = IssueRef::parse(local, parent)?;
        if self
            .for_board(at.board)
            .await?
            .deletions
            .deleted(at.board, at.id)
            .await?
        {
            return Ok(());
        }
        self.relationship_issue(local, callers, parent, true).await?;
        Ok(())
    }

    async fn scoped_change_event(
        &self,
        local: &str,
        callers: &impl BoardCallers,
        source: &str,
        graph: &IssueGraph,
        action: RelationshipAction,
    ) -> Result<RelationshipEvent> {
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
                    self.require_removable_parent(local, callers, previous).await?;
                }
                child_placed(source.into(), parent, anchor(before).await?, previous_parent)
            }
            A::ReorderChild { child, before } => child_placed(
                edit(&child).await?,
                source.into(),
                anchor(before).await?,
                Some(source.into()),
            ),
            A::RemoveParent => {
                let parent = graph.parent(source).ok_or(RelationshipError::Missing)?;
                self.require_removable_parent(local, callers, parent).await?;
                child_removed(source.into(), parent.into())
            }
            A::AddBlockedBy { blocker } => dependency_added(source.into(), edit(&blocker).await?),
            A::RemoveBlockedBy { blocker } => dependency_removed(source.into(), edit(&blocker).await?),
            A::AddBlocks { blocked } => dependency_added(edit(&blocked).await?, source.into()),
            A::RemoveBlocks { blocked } => dependency_removed(edit(&blocked).await?, source.into()),
            A::AddRelated { issue_id } => related_added(source.into(), edit(&issue_id).await?),
            A::RemoveRelated { issue_id } => related_removed(source.into(), edit(&issue_id).await?),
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
            let (cursor, graph) = self.tenant_graph_at(head).await?;
            let source_key = IssueRef { board, id: &source.id }.qualified();
            let event = Box::pin(self.scoped_change_event(board, callers, &source_key, &graph, action.clone())).await?;
            graph.evolve(&event)?;
            let command = RelationshipCommand { event };
            match self
                .commit_relationship_at(board, &caller.actor(), &command, cursor)
                .await?
            {
                Guarded::Committed => return self.scoped_relationships(board, callers, id).await,
                Guarded::Moved | Guarded::Rejected(RelationshipError::ParentChanged) => {}
                Guarded::Rejected(error) => return Err(error.into()),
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
                for issue in self
                    .for_board(target)
                    .await?
                    .visible_relationship_issues(target, &caller, &ids)
                    .await?
                {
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
