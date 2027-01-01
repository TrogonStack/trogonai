use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{GraphIndex, IssueGraph, RelationshipError, RelationshipEvent, RelationshipEventCase, v1};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EdgeKey {
    pub kind: String,
    pub from: String,
    pub to: String,
}

impl EdgeKey {
    pub fn from_event(event: &RelationshipEvent) -> Self {
        let (from, to) = event.endpoints();
        Self {
            kind: event.kind().into(),
            from: from.into(),
            to: to.into(),
        }
    }
}

#[derive(Debug)]
pub struct RefusedEdge {
    pub edge: EdgeKey,
    pub conflicting_path: Vec<String>,
}

pub struct ChildOrder<'a> {
    pub parent: &'a str,
    pub desired: &'a [String],
    pub baseline: Option<&'a [String]>,
}

#[derive(Default)]
pub struct CopiedEdges {
    index: GraphIndex,
    pub applied: Vec<RelationshipEvent>,
    pub quarantined: Vec<RefusedEdge>,
}

impl CopiedEdges {
    /// Preserve the destination order if the source kept its shared children in the same order.
    pub(super) fn reorder(&mut self, order: ChildOrder<'_>) -> Result<(), RelationshipError> {
        let desired: Vec<_> = order
            .desired
            .iter()
            .filter(|id| self.index.parent(id) == Some(order.parent))
            .collect();
        if let Some(prior) = order.baseline {
            let before = prior.iter().filter(|id| desired.contains(id));
            let after = desired.iter().copied().filter(|id| prior.contains(id));
            if before.eq(after) {
                return Ok(());
            }
        }
        // Place each child before its already ordered successor, working from right to left.
        for position in (0..desired.len()).rev() {
            let siblings = self
                .index
                .children
                .get(order.parent)
                .ok_or(RelationshipError::ParentChanged)?;
            if siblings.iter().filter(|id| desired.contains(id)).nth(position) == Some(desired[position]) {
                continue;
            }
            let change = RelationshipEventCase::ChildPlaced(Box::new(v1::ChildPlaced {
                child_issue_id: desired[position].clone(),
                parent_issue_id: order.parent.into(),
                before_issue_id: desired.get(position + 1).copied().cloned(),
                previous_parent_issue_id: Some(order.parent.into()),
            }));
            self.index.validate(&change)?;
            self.index.apply(&change);
            self.applied.push(RelationshipEvent { event: Some(change) });
        }
        Ok(())
    }
}

fn dependency_path(graph: &GraphIndex, from: &str, to: &str) -> Vec<String> {
    let mut previous = BTreeMap::new();
    let mut queue = VecDeque::from([from.to_owned()]);
    let mut seen = BTreeSet::from([from.to_owned()]);
    while let Some(current) = queue.pop_front() {
        if current == to {
            let mut path = vec![current];
            while let Some(parent) = path.last().and_then(|id| previous.get(id)) {
                path.push(String::clone(parent));
            }
            path.reverse();
            return path;
        }
        let next: BTreeSet<_> = graph.relationships(&current).blocked_by.into_iter().collect();
        for other in next {
            if seen.insert(other.clone()) {
                previous.insert(other.clone(), current.clone());
                queue.push_back(other);
            }
        }
    }
    Vec::new()
}

fn cycle_path(graph: &GraphIndex, event: &RelationshipEvent) -> Vec<String> {
    match event.event.as_ref() {
        Some(RelationshipEventCase::DependencyAdded(edge)) => {
            dependency_path(graph, &edge.blocker_issue_id, &edge.blocked_issue_id)
        }
        Some(RelationshipEventCase::ChildPlaced(edge)) => {
            let mut path = vec![edge.parent_issue_id.clone()];
            let mut cursor = edge.parent_issue_id.as_str();
            while cursor != edge.child_issue_id {
                let Some(next) = graph.parent(cursor) else {
                    return Vec::new();
                };
                path.push(next.into());
                cursor = next;
            }
            path
        }
        Some(RelationshipEventCase::RelatedAdded(edge)) if edge.issue_id == edge.other_issue_id => {
            vec![edge.issue_id.clone()]
        }
        _ => Vec::new(),
    }
}

pub fn copy_edges(graph: &IssueGraph, edges: &[RelationshipEvent]) -> Result<CopiedEdges, RelationshipError> {
    let mut ordered: Vec<_> = edges.iter().map(|event| (EdgeKey::from_event(event), event)).collect();
    ordered.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut result = CopiedEdges {
        index: GraphIndex::from(graph),
        ..Default::default()
    };
    for (edge, event) in ordered {
        let change = event.event.as_ref().ok_or(RelationshipError::InvalidEvent)?;
        match result.index.validate(change) {
            Ok(()) => {
                result.index.apply(change);
                result.applied.push(event.clone());
            }
            Err(RelationshipError::AlreadyExists) => {}
            Err(RelationshipError::Cycle) => {
                let conflicting_path = cycle_path(&result.index, event);
                if conflicting_path.is_empty() {
                    return Err(RelationshipError::InvalidEvent);
                }
                result.quarantined.push(RefusedEdge { edge, conflicting_path });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
