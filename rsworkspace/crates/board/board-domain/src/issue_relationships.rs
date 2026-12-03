use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, WritePrecondition,
};

pub const GRAPH_ID: &str = "relationships";
const MAX_CHILDREN: usize = 100;
const MAX_SUB_LEVELS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelationshipAction {
    SetParent { parent: String, before: Option<String> },
    RemoveParent,
    ReorderChild { child: String, before: Option<String> },
    AddBlockedBy { blocker: String },
    RemoveBlockedBy { blocker: String },
    AddBlocks { blocked: String },
    RemoveBlocks { blocked: String },
    MarkDuplicate { canonical: String },
    UnmarkDuplicate,
    AddRelated { issue_id: String },
    RemoveRelated { issue_id: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub total: u32,
    pub completed: u32,
    pub percent_completed: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyIssue {
    pub board_id: String,
    pub issue_id: String,
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub closed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRelationships {
    #[serde(default)]
    pub hierarchy_issues: BTreeMap<String, HierarchyIssue>,
    pub issue_id: String,
    pub parent: Option<String>,
    pub children: Vec<String>,
    pub blocked_by: Vec<String>,
    pub blocks: Vec<String>,
    pub duplicate_of: Option<String>,
    pub duplicates: Vec<String>,
    pub related: Vec<String>,
    pub progress: Progress,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueGraph {
    parents: BTreeMap<String, String>,
    children: BTreeMap<String, Vec<String>>,
    blockers: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    related: BTreeSet<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RelationshipEvent {
    Relocated {
        previous: String,
        current: String,
    },
    RelatedAdded {
        issue: String,
        other: String,
    },
    RelatedRemoved {
        issue: String,
        other: String,
    },
    ChildPlaced {
        child: String,
        parent: String,
        before: Option<String>,
        previous_parent: Option<String>,
    },
    ChildRemoved {
        child: String,
        parent: String,
    },
    DependencyAdded {
        blocked: String,
        blocker: String,
    },
    DependencyRemoved {
        blocked: String,
        blocker: String,
    },
}

impl RelationshipEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Relocated { .. } => "issue.relocated",
            Self::RelatedAdded { .. } => "issue.related_added",
            Self::RelatedRemoved { .. } => "issue.related_removed",
            Self::ChildPlaced { .. } => "issue.child_placed",
            Self::ChildRemoved { .. } => "issue.child_removed",
            Self::DependencyAdded { .. } => "issue.dependency_added",
            Self::DependencyRemoved { .. } => "issue.dependency_removed",
        }
    }
    pub fn endpoints(&self) -> (&str, &str) {
        match self {
            Self::Relocated { previous, current } => (previous, current),
            Self::RelatedAdded { issue, other } | Self::RelatedRemoved { issue, other } => (issue, other),
            Self::ChildPlaced { child, parent, .. } | Self::ChildRemoved { child, parent } => (child, parent),
            Self::DependencyAdded { blocked, blocker } | Self::DependencyRemoved { blocked, blocker } => {
                (blocked, blocker)
            }
        }
    }
    pub fn affected(&self) -> Vec<&str> {
        let (issue, related) = self.endpoints();
        let mut ids = vec![issue, related];
        if let Self::ChildPlaced {
            before,
            previous_parent,
            ..
        } = self
        {
            ids.extend(previous_parent.as_deref());
            ids.extend(before.as_deref());
        }
        ids
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RelationshipError {
    #[error("the issue hierarchy changed concurrently")]
    ParentChanged,
    #[error("issue relationship would create a cycle")]
    Cycle,
    #[error("maximum of eight nested sub-issue levels exceeded")]
    HierarchyDepth,
    #[error("a parent can have at most 100 direct children")]
    ChildLimit,
    #[error("ordering anchor must be a different child of this parent")]
    InvalidAnchor,
    #[error("the issue relationship does not exist")]
    Missing,
    #[error("the issue relationship already exists")]
    AlreadyExists,
}

impl IssueGraph {
    fn pair(a: &str, b: &str) -> (String, String) {
        (a.min(b).into(), a.max(b).into())
    }
    pub fn parent(&self, child: &str) -> Option<&str> {
        self.parents.get(child).map(String::as_str)
    }

    pub fn relationships(&self, id: &str) -> IssueRelationships {
        IssueRelationships {
            related: self
                .related
                .iter()
                .filter_map(|(a, b)| {
                    if a == id {
                        Some(b.clone())
                    } else if b == id {
                        Some(a.clone())
                    } else {
                        None
                    }
                })
                .collect(),
            issue_id: id.into(),
            parent: self.parent(id).map(str::to_owned),
            children: self.children.get(id).cloned().unwrap_or_default(),
            blocked_by: self.blockers.get(id).into_iter().flatten().cloned().collect(),
            blocks: self
                .blockers
                .iter()
                .filter(|(_, blockers)| blockers.contains(id))
                .map(|(issue, _)| issue.clone())
                .collect(),
            ..Default::default()
        }
    }

    fn subtree_height(&self, issue: &str) -> usize {
        self.children
            .get(issue)
            .into_iter()
            .flatten()
            .map(|child| 1 + self.subtree_height(child))
            .max()
            .unwrap_or(0)
    }

    fn reaches(&self, start: &str, target: &str) -> bool {
        let mut pending = vec![start];
        let mut visited = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if id == target {
                return true;
            }
            if visited.insert(id) {
                pending.extend(self.blockers.get(id).into_iter().flatten().map(String::as_str));
            }
        }
        false
    }

    fn validate(&self, event: &RelationshipEvent) -> Result<(), RelationshipError> {
        match event {
            RelationshipEvent::Relocated { previous, current } => {
                if previous == current {
                    return Err(RelationshipError::AlreadyExists);
                }
            }
            RelationshipEvent::RelatedAdded { issue, other } => {
                if issue == other {
                    return Err(RelationshipError::Cycle);
                }
                if self.related.contains(&Self::pair(issue, other)) {
                    return Err(RelationshipError::AlreadyExists);
                }
            }
            RelationshipEvent::RelatedRemoved { issue, other } => {
                if !self.related.contains(&Self::pair(issue, other)) {
                    return Err(RelationshipError::Missing);
                }
            }
            RelationshipEvent::ChildPlaced {
                child,
                parent,
                before,
                previous_parent,
            } => {
                if self.parent(child) != previous_parent.as_deref() {
                    return Err(RelationshipError::ParentChanged);
                }
                if before
                    .as_ref()
                    .is_some_and(|id| id == child || self.parent(id) != Some(parent))
                {
                    return Err(RelationshipError::InvalidAnchor);
                }
                let mut depth = 0;
                let mut ancestor = Some(parent.as_str());
                while let Some(id) = ancestor {
                    if id == child {
                        return Err(RelationshipError::Cycle);
                    }
                    depth += 1;
                    ancestor = self.parent(id);
                }
                if depth + self.subtree_height(child) > MAX_SUB_LEVELS {
                    return Err(RelationshipError::HierarchyDepth);
                }
                if self.parent(child) != Some(parent)
                    && self.children.get(parent).is_some_and(|c| c.len() >= MAX_CHILDREN)
                {
                    return Err(RelationshipError::ChildLimit);
                }
            }
            RelationshipEvent::ChildRemoved { child, parent } => {
                if self.parent(child) != Some(parent) {
                    return Err(RelationshipError::ParentChanged);
                }
            }
            RelationshipEvent::DependencyAdded { blocked, blocker } => {
                if self.reaches(blocker, blocked) {
                    return Err(RelationshipError::Cycle);
                }
                if self.blockers.get(blocked).is_some_and(|ids| ids.contains(blocker)) {
                    return Err(RelationshipError::AlreadyExists);
                }
            }
            RelationshipEvent::DependencyRemoved { blocked, blocker } => {
                if !self.blockers.get(blocked).is_some_and(|ids| ids.contains(blocker)) {
                    return Err(RelationshipError::Missing);
                }
            }
        }
        Ok(())
    }

    fn detach(&mut self, child: &str) {
        if let Some(old) = self.parents.remove(child)
            && let Some(children) = self.children.get_mut(&old)
        {
            children.retain(|id| id != child);
            if children.is_empty() {
                self.children.remove(&old);
            }
        }
    }
}

impl Evolve<RelationshipEvent> for IssueGraph {
    type Error = RelationshipError;
    fn evolve(mut self, event: &RelationshipEvent) -> Result<Self, Self::Error> {
        self.validate(event)?;
        match event {
            RelationshipEvent::Relocated { previous, current } => {
                let relocate = |id: String| if &id == previous { current.clone() } else { id };
                self.parents = self
                    .parents
                    .into_iter()
                    .map(|(child, parent)| (relocate(child), relocate(parent)))
                    .collect();
                self.children = self
                    .children
                    .into_iter()
                    .map(|(parent, children)| (relocate(parent), children.into_iter().map(&relocate).collect()))
                    .collect();
                self.blockers = self
                    .blockers
                    .into_iter()
                    .map(|(blocked, blockers)| (relocate(blocked), blockers.into_iter().map(&relocate).collect()))
                    .collect();
                self.related = self
                    .related
                    .into_iter()
                    .map(|(a, b)| Self::pair(&relocate(a), &relocate(b)))
                    .collect();
            }
            RelationshipEvent::RelatedAdded { issue, other } => {
                self.related.insert(Self::pair(issue, other));
            }
            RelationshipEvent::RelatedRemoved { issue, other } => {
                self.related.remove(&Self::pair(issue, other));
            }
            RelationshipEvent::ChildPlaced {
                child, parent, before, ..
            } => {
                self.detach(child);
                self.parents.insert(child.clone(), parent.clone());
                let siblings = self.children.entry(parent.clone()).or_default();
                let index = before
                    .as_ref()
                    .and_then(|id| siblings.iter().position(|i| i == id))
                    .unwrap_or(siblings.len());
                siblings.insert(index, child.clone());
            }
            RelationshipEvent::ChildRemoved { child, .. } => self.detach(child),
            RelationshipEvent::DependencyAdded { blocked, blocker } => {
                self.blockers
                    .entry(blocked.clone())
                    .or_default()
                    .insert(blocker.clone());
            }
            RelationshipEvent::DependencyRemoved { blocked, blocker } => {
                if let Some(ids) = self.blockers.get_mut(blocked) {
                    ids.remove(blocker);
                    if ids.is_empty() {
                        self.blockers.remove(blocked);
                    }
                }
            }
        }
        Ok(self)
    }
}

pub struct RelationshipCommand {
    pub event: RelationshipEvent,
}

impl Decider for RelationshipCommand {
    type StreamId = str;
    type State = IssueGraph;
    type Event = RelationshipEvent;
    type DecideError = RelationshipError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        GRAPH_ID
    }
    fn decide(state: &IssueGraph, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.validate(&command.event)?;
        Ok(Decision::event(command.event.clone()))
    }
}

impl trogon_decider::StateSnapshot for IssueGraph {
    type Payload = Self;
}
impl AsRef<Self> for IssueGraph {
    fn as_ref(&self) -> &Self {
        self
    }
}
impl trogon_decider_runtime::SnapshotType for IssueGraph {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;
    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        trogon_decider_runtime::SnapshotTypeName::new("board.issue_relationships.v1")
    }
}

impl trogon_decider_runtime::EventIdentity for RelationshipEvent {}
impl EventType for RelationshipEvent {
    type Error = std::convert::Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.kind())
    }
}
impl EventEncode for RelationshipEvent {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}
impl EventDecode for RelationshipEvent {
    type Error = serde_json::Error;
    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if !matches!(
            data.event_type,
            "issue.relocated"
                | "issue.related_added"
                | "issue.related_removed"
                | "issue.child_placed"
                | "issue.child_removed"
                | "issue.dependency_added"
                | "issue.dependency_removed"
        ) {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let event: Self = serde_json::from_slice(data.payload)?;
        if data.event_type != event.kind() {
            return Err(serde::de::Error::custom("issue relationship event type mismatch"));
        }
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attach(child: &str, parent: &str) -> RelationshipEvent {
        RelationshipEvent::ChildPlaced {
            child: child.into(),
            parent: parent.into(),
            before: None,
            previous_parent: None,
        }
    }

    #[test]
    fn moving_a_subtree_checks_descendants_and_preserves_order_when_rejected() {
        let mut graph = IssueGraph::default();
        for n in 0..MAX_SUB_LEVELS {
            graph = graph.evolve(&attach(&(n + 1).to_string(), &n.to_string())).unwrap();
        }
        graph = graph.evolve(&attach("child", "other")).unwrap();
        assert_eq!(
            graph.validate(&attach("other", "7")),
            Err(RelationshipError::HierarchyDepth)
        );
        assert_eq!(graph.validate(&attach("0", "8")), Err(RelationshipError::Cycle));
        assert!(graph.validate(&attach("other", "6")).is_ok());
        assert_eq!(graph.relationships("other").children, ["child"]);
    }

    #[test]
    fn full_parent_can_reorder_but_not_insert_an_extra_child() {
        let mut graph = IssueGraph::default();
        for n in 0..MAX_CHILDREN {
            graph = graph.evolve(&attach(&n.to_string(), "parent")).unwrap();
        }
        assert_eq!(
            graph.validate(&attach("extra", "parent")),
            Err(RelationshipError::ChildLimit)
        );
        let place = RelationshipEvent::ChildPlaced {
            child: "99".into(),
            parent: "parent".into(),
            before: Some("0".into()),
            previous_parent: Some("parent".into()),
        };
        graph = graph.evolve(&place).unwrap();
        assert_eq!(&graph.relationships("parent").children[..2], ["99", "0"]);
    }
}
