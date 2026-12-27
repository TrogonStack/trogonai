use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{IssueGraph, RelationshipError, RelationshipEvent, RelationshipEventCase};
use trogon_decider::Evolve;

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

#[derive(Default)]
pub struct CopiedEdges {
    pub applied: Vec<RelationshipEvent>,
    pub quarantined: Vec<RefusedEdge>,
}

fn dependency_path(graph: &IssueGraph, from: &str, to: &str) -> Vec<String> {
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

fn cycle_path(graph: &IssueGraph, event: &RelationshipEvent) -> Vec<String> {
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

pub fn copy_edges(graph: &IssueGraph, edges: Vec<RelationshipEvent>) -> Result<CopiedEdges, RelationshipError> {
    let mut ordered: Vec<_> = edges
        .into_iter()
        .map(|event| (EdgeKey::from_event(&event), event))
        .collect();
    ordered.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut current = graph.clone();
    let mut result = CopiedEdges::default();
    for (edge, event) in ordered {
        match current.clone().evolve(&event) {
            Ok(next) => {
                result.applied.push(event);
                current = next;
            }
            Err(RelationshipError::AlreadyExists) => {}
            Err(RelationshipError::Cycle) => {
                let conflicting_path = cycle_path(&current, &event);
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
