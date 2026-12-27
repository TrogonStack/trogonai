use std::collections::BTreeMap;

use super::{FeedPayload, Visibility};
use crate::{
    issue_relationships::{BoardCallers, IssueRef, map_references},
    issues::IssueEvent,
};
use anyhow::Result;
use board_domain::{board::AccessContext, issue::Issue, issue_relationships::RelationshipEvent};

impl Visibility {
    async fn targets(
        &self,
        board: &str,
        caller: &AccessContext,
        remote: Option<&impl BoardCallers>,
        ids: &[&str],
    ) -> Result<Option<Vec<Issue>>> {
        if board == self.board {
            return self.store.visible_issue_endpoints(board, caller, ids).await;
        }
        let Some(remote) = remote else {
            return Ok(None);
        };
        let Some(who) = remote.caller(board).await? else {
            return Ok(None);
        };
        if who.access.principal != caller.principal {
            return Ok(None);
        }
        self.store.visible_issue_endpoints(board, &who.access, ids).await
    }

    pub(super) async fn relationship(
        &self,
        mut change: RelationshipEvent,
        origin: &str,
        actor: &str,
        caller: &AccessContext,
        remote: Option<&impl BoardCallers>,
    ) -> Result<Option<FeedPayload>> {
        let mut grouped = BTreeMap::<&str, Vec<&str>>::new();
        for endpoint in change.affected() {
            let endpoint = IssueRef::parse(origin, endpoint)?;
            grouped.entry(endpoint.board).or_default().push(endpoint.id);
        }
        if !grouped.contains_key(self.board.as_str()) {
            return Ok(None);
        }
        let mut local = Vec::new();
        for (board, ids) in grouped {
            let Some(issues) = self.targets(board, caller, remote, &ids).await? else {
                return Ok(None);
            };
            if board == self.board {
                local = issues;
            }
        }
        let Some(issue) = local
            .into_iter()
            .find(|issue| self.filter.matches_issue(change.kind(), issue, actor))
        else {
            return Ok(None);
        };
        map_references(&mut change, |id| Ok(IssueRef::parse(origin, id)?.relative(&self.board)))?;
        Ok(Some(FeedPayload::IssueRelationship {
            thread: issue.thread_id,
            channel: issue.data.channel,
            change,
        }))
    }

    pub(super) async fn duplicate_relationship(
        &self,
        event: &IssueEvent,
        origin: &str,
        caller: &AccessContext,
        remote: Option<&impl BoardCallers>,
    ) -> Result<Option<FeedPayload>> {
        let Some(change) = &event.duplicate_change else {
            return Ok(None);
        };
        for (kind, target) in [
            ("issue.duplicate_marked", &change.current),
            ("issue.duplicate_unmarked", &change.previous),
        ] {
            let Some(target) = target else { continue };
            let target = IssueRef::parse(origin, target)?;
            if target.board != self.board
                || (origin == self.board
                    && self.filter.thread.as_ref() != board_domain::board::issue_thread_id(target.id).as_ref())
            {
                continue;
            }
            let Some(mut issues) = self.targets(target.board, caller, remote, &[target.id]).await? else {
                continue;
            };
            let Some(canonical) = issues.pop() else {
                continue;
            };
            if !self.filter.matches_issue(kind, &canonical, &event.actor) {
                continue;
            }
            if self
                .targets(origin, caller, remote, &[&event.issue.id])
                .await?
                .is_none()
            {
                continue;
            }
            return Ok(Some(FeedPayload::DuplicateRelationship {
                thread: canonical.thread_id,
                channel: canonical.data.channel,
                source_issue_id: IssueRef {
                    board: origin,
                    id: &event.issue.id,
                }
                .relative(&self.board),
                canonical_issue_id: canonical.id,
                kind: kind.into(),
            }));
        }
        Ok(None)
    }
}
