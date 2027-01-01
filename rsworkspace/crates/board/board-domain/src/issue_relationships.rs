pub use crate::constants::GRAPH_ID;
use crate::constants::{MAX_CHILDREN, MAX_SUB_LEVELS};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use trogon_decider::{Active, Decider, Decision, Evolve, StateSnapshot, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};

pub use trogonai_board_proto::relationships::{RelationshipEventCase, state_v1, v1};

pub type RelationshipEvent = v1::RelationshipEvent;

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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[repr(transparent)]
#[serde(try_from = "state_v1::IssueGraphSnapshot")]
pub struct IssueGraph(state_v1::IssueGraphSnapshot);

impl Eq for IssueGraph {}

impl Deref for IssueGraph {
    type Target = state_v1::IssueGraphSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("issue hierarchy snapshot contains inconsistent parent and child indexes")]
pub struct InconsistentHierarchyError;

impl TryFrom<state_v1::IssueGraphSnapshot> for IssueGraph {
    type Error = InconsistentHierarchyError;

    fn try_from(value: state_v1::IssueGraphSnapshot) -> Result<Self, Self::Error> {
        let graph = Self(value);
        if !graph.has_consistent_hierarchy() {
            return Err(InconsistentHierarchyError);
        }
        Ok(graph)
    }
}

impl From<IssueGraph> for state_v1::IssueGraphSnapshot {
    fn from(value: IssueGraph) -> Self {
        value.0
    }
}

impl AsRef<state_v1::IssueGraphSnapshot> for IssueGraph {
    fn as_ref(&self) -> &state_v1::IssueGraphSnapshot {
        &self.0
    }
}

#[derive(Clone, Debug, Default)]
struct GraphIndex {
    parents: BTreeMap<String, String>,
    children: BTreeMap<String, Vec<String>>,
    blockers: BTreeMap<String, BTreeSet<String>>,
    related: BTreeSet<(String, String)>,
}

impl From<&IssueGraph> for GraphIndex {
    fn from(graph: &IssueGraph) -> Self {
        let state = &graph.0;
        Self {
            parents: state
                .parents
                .iter()
                .map(|entry| (entry.child_issue_id.clone(), entry.parent_issue_id.clone()))
                .collect(),
            children: state
                .children
                .iter()
                .map(|entry| (entry.parent_issue_id.clone(), entry.child_issue_ids.clone()))
                .collect(),
            blockers: state
                .blockers
                .iter()
                .map(|entry| {
                    (
                        entry.blocked_issue_id.clone(),
                        entry.blocker_issue_ids.iter().cloned().collect::<BTreeSet<_>>(),
                    )
                })
                .collect(),
            related: state
                .related
                .iter()
                .map(|entry| (entry.issue_id.clone(), entry.other_issue_id.clone()))
                .collect(),
        }
    }
}

impl From<GraphIndex> for IssueGraph {
    fn from(index: GraphIndex) -> Self {
        Self(state_v1::IssueGraphSnapshot {
            transfers: Vec::new(),
            parents: index
                .parents
                .into_iter()
                .map(|(child, parent)| state_v1::ParentEntry {
                    child_issue_id: child,
                    parent_issue_id: parent,
                })
                .collect(),
            children: index
                .children
                .into_iter()
                .map(|(parent, children)| state_v1::ChildrenEntry {
                    parent_issue_id: parent,
                    child_issue_ids: children,
                })
                .collect(),
            blockers: index
                .blockers
                .into_iter()
                .map(|(blocked, blockers)| state_v1::BlockerEntry {
                    blocked_issue_id: blocked,
                    blocker_issue_ids: blockers.into_iter().collect(),
                })
                .collect(),
            related: index
                .related
                .into_iter()
                .map(|(issue, other)| state_v1::RelatedEntry {
                    issue_id: issue,
                    other_issue_id: other,
                })
                .collect(),
        })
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
    #[error("protobuf relationship event is missing its event")]
    InvalidEvent,
}

impl GraphIndex {
    fn pair(a: &str, b: &str) -> (String, String) {
        (a.min(b).into(), a.max(b).into())
    }

    fn parent(&self, child: &str) -> Option<&str> {
        self.parents.get(child).map(String::as_str)
    }

    fn relationships(&self, id: &str) -> IssueRelationships {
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

    fn validate(&self, event: &RelationshipEventCase) -> Result<(), RelationshipError> {
        check_relationship_input(event)?;
        self.check_graph(event)
    }

    fn check_graph(&self, event: &RelationshipEventCase) -> Result<(), RelationshipError> {
        match event {
            RelationshipEventCase::TransferDecided(_) => return Err(RelationshipError::InvalidEvent),
            RelationshipEventCase::Relocated(_) => {}
            RelationshipEventCase::RelatedAdded(event) => {
                if self
                    .related
                    .contains(&Self::pair(&event.issue_id, &event.other_issue_id))
                {
                    return Err(RelationshipError::AlreadyExists);
                }
            }
            RelationshipEventCase::RelatedRemoved(event) => {
                if !self
                    .related
                    .contains(&Self::pair(&event.issue_id, &event.other_issue_id))
                {
                    return Err(RelationshipError::Missing);
                }
            }
            RelationshipEventCase::ChildPlaced(event) => {
                if self.parent(&event.child_issue_id) != event.previous_parent_issue_id.as_deref() {
                    return Err(RelationshipError::ParentChanged);
                }
                if event
                    .before_issue_id
                    .as_ref()
                    .is_some_and(|id| self.parent(id) != Some(&event.parent_issue_id))
                {
                    return Err(RelationshipError::InvalidAnchor);
                }
                let mut depth = 0;
                let mut ancestor = Some(event.parent_issue_id.as_str());
                while let Some(id) = ancestor {
                    if id == event.child_issue_id {
                        return Err(RelationshipError::Cycle);
                    }
                    depth += 1;
                    ancestor = self.parent(id);
                }
                if depth + self.subtree_height(&event.child_issue_id) > MAX_SUB_LEVELS {
                    return Err(RelationshipError::HierarchyDepth);
                }
                if self.parent(&event.child_issue_id) != Some(&event.parent_issue_id)
                    && self
                        .children
                        .get(&event.parent_issue_id)
                        .is_some_and(|children| children.len() >= MAX_CHILDREN)
                {
                    return Err(RelationshipError::ChildLimit);
                }
            }
            RelationshipEventCase::ChildRemoved(event) => {
                if self.parent(&event.child_issue_id) != Some(&event.parent_issue_id) {
                    return Err(RelationshipError::ParentChanged);
                }
            }
            RelationshipEventCase::DependencyAdded(event) => {
                if self.reaches(&event.blocker_issue_id, &event.blocked_issue_id) {
                    return Err(RelationshipError::Cycle);
                }
                if self
                    .blockers
                    .get(&event.blocked_issue_id)
                    .is_some_and(|ids| ids.contains(&event.blocker_issue_id))
                {
                    return Err(RelationshipError::AlreadyExists);
                }
            }
            RelationshipEventCase::DependencyRemoved(event) => {
                if !self
                    .blockers
                    .get(&event.blocked_issue_id)
                    .is_some_and(|ids| ids.contains(&event.blocker_issue_id))
                {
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

    fn apply(&mut self, event: &RelationshipEventCase) {
        match event {
            RelationshipEventCase::TransferDecided(_) => unreachable!(),
            RelationshipEventCase::Relocated(event) => {
                let relocate = |id: String| {
                    if id == event.previous_issue_id {
                        event.current_issue_id.clone()
                    } else {
                        id
                    }
                };
                self.parents = std::mem::take(&mut self.parents)
                    .into_iter()
                    .map(|(child, parent)| (relocate(child), relocate(parent)))
                    .collect();
                self.children = std::mem::take(&mut self.children)
                    .into_iter()
                    .map(|(parent, children)| (relocate(parent), children.into_iter().map(&relocate).collect()))
                    .collect();
                self.blockers = std::mem::take(&mut self.blockers)
                    .into_iter()
                    .map(|(blocked, blockers)| (relocate(blocked), blockers.into_iter().map(&relocate).collect()))
                    .collect();
                self.related = std::mem::take(&mut self.related)
                    .into_iter()
                    .map(|(a, b)| Self::pair(&relocate(a), &relocate(b)))
                    .collect();
            }
            RelationshipEventCase::RelatedAdded(event) => {
                self.related.insert(Self::pair(&event.issue_id, &event.other_issue_id));
            }
            RelationshipEventCase::RelatedRemoved(event) => {
                self.related.remove(&Self::pair(&event.issue_id, &event.other_issue_id));
            }
            RelationshipEventCase::ChildPlaced(event) => {
                self.detach(&event.child_issue_id);
                self.parents
                    .insert(event.child_issue_id.clone(), event.parent_issue_id.clone());
                let siblings = self.children.entry(event.parent_issue_id.clone()).or_default();
                let index = event
                    .before_issue_id
                    .as_ref()
                    .and_then(|id| siblings.iter().position(|sibling| sibling == id))
                    .unwrap_or(siblings.len());
                siblings.insert(index, event.child_issue_id.clone());
            }
            RelationshipEventCase::ChildRemoved(event) => self.detach(&event.child_issue_id),
            RelationshipEventCase::DependencyAdded(event) => {
                self.blockers
                    .entry(event.blocked_issue_id.clone())
                    .or_default()
                    .insert(event.blocker_issue_id.clone());
            }
            RelationshipEventCase::DependencyRemoved(event) => {
                if let Some(ids) = self.blockers.get_mut(&event.blocked_issue_id) {
                    ids.remove(&event.blocker_issue_id);
                    if ids.is_empty() {
                        self.blockers.remove(&event.blocked_issue_id);
                    }
                }
            }
        }
    }
}

impl IssueGraph {
    /// Check the redundant hierarchy indexes before trusting a persisted replay position.
    fn has_consistent_hierarchy(&self) -> bool {
        let parents: BTreeMap<_, _> = self
            .parents
            .iter()
            .map(|edge| (edge.child_issue_id.as_str(), edge.parent_issue_id.as_str()))
            .collect();
        if parents.len() != self.parents.len() {
            return false;
        }
        let mut child_lists = BTreeSet::new();
        let mut children = BTreeSet::new();
        for entry in &self.children {
            if !child_lists.insert(entry.parent_issue_id.as_str()) || entry.child_issue_ids.len() > MAX_CHILDREN {
                return false;
            }
            for child in &entry.child_issue_ids {
                if parents.get(child.as_str()) != Some(&entry.parent_issue_id.as_str())
                    || !children.insert(child.as_str())
                {
                    return false;
                }
            }
        }
        children.len() == parents.len()
            && parents.keys().all(|child| {
                let mut ancestor = *child;
                for _ in 0..MAX_SUB_LEVELS {
                    let Some(parent) = parents.get(ancestor) else {
                        return true;
                    };
                    ancestor = parent;
                }
                !parents.contains_key(ancestor)
            })
    }

    pub fn parent(&self, child: &str) -> Option<&str> {
        self.0
            .parents
            .iter()
            .rev()
            .find(|entry| entry.child_issue_id == child)
            .map(|entry| entry.parent_issue_id.as_str())
    }

    pub fn relationships(&self, id: &str) -> IssueRelationships {
        GraphIndex::from(self).relationships(id)
    }
}

impl Evolve<RelationshipEvent> for IssueGraph {
    type Error = RelationshipError;

    fn evolve(self, event: &RelationshipEvent) -> Result<Self, Self::Error> {
        let event = event.event.as_ref().ok_or(RelationshipError::InvalidEvent)?;
        let mut index = GraphIndex::from(&self);
        let mut receipts = self.0.transfers;
        if let RelationshipEventCase::TransferDecided(receipt) = event {
            if receipts
                .iter()
                .any(|r| r.transfer_id == receipt.transfer_id && r.step == receipt.step)
            {
                return Err(RelationshipError::InvalidEvent);
            }
            for mutation in &receipt.applied {
                let change = mutation.event.as_ref().ok_or(RelationshipError::InvalidEvent)?;
                index.validate(change)?;
                index.apply(change);
            }
            receipts.push((**receipt).clone());
        } else {
            index.validate(event)?;
            index.apply(event);
        }
        let mut next = IssueGraph::from(index);
        next.0.transfers = receipts;
        Ok(next)
    }
}

impl Terminal for IssueGraph {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

pub mod edge_copy;

pub struct TransferGraphCommand {
    pub transfer_id: String,
    pub step: String,
    pub input_digest: Vec<u8>,
    pub changes: Vec<RelationshipEvent>,
}

#[derive(Debug, thiserror::Error)]
pub enum TransferGraphError {
    #[error("transfer graph step already recorded")]
    Recorded(v1::TransferRelationshipDecision),
    #[error("conflicting transfer graph input")]
    Conflict,
    #[error(transparent)]
    Graph(#[from] RelationshipError),
}

impl Decider for TransferGraphCommand {
    type StreamId = str;
    type State = IssueGraph;
    type Event = RelationshipEvent;
    type DecideError = TransferGraphError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        GRAPH_ID
    }
    fn decide(graph: Active<IssueGraph>, cmd: &Self) -> Result<Decision<Self>, TransferGraphError> {
        let graph = graph.into_state();
        Ok(Decision::event(RelationshipEvent {
            event: Some(cmd.receipt(graph, None)?.into()),
        }))
    }
}

impl TransferGraphCommand {
    pub fn receipt(
        &self,
        graph: &IssueGraph,
        order: Option<edge_copy::ChildOrder<'_>>,
    ) -> Result<v1::TransferRelationshipDecision, TransferGraphError> {
        let cmd = self;
        if let Some(prior) = graph
            .transfers
            .iter()
            .find(|r| r.transfer_id == cmd.transfer_id && r.step == cmd.step)
        {
            return Err(if prior.input_digest == cmd.input_digest {
                TransferGraphError::Recorded(prior.clone())
            } else {
                TransferGraphError::Conflict
            });
        }
        let mut copy = edge_copy::copy_edges(graph, &cmd.changes)?;
        if let Some(order) = order {
            copy.reorder(order).map_err(|_| TransferGraphError::Conflict)?;
        }
        let receipt = v1::TransferRelationshipDecision {
            transfer_id: cmd.transfer_id.clone(),
            step: cmd.step.clone(),
            input_digest: cmd.input_digest.clone(),
            applied: copy.applied,
            quarantined: copy
                .quarantined
                .into_iter()
                .map(|r| v1::TransferEdgeQuarantined {
                    edge_kind: r.edge.kind,
                    from_issue_id: r.edge.from,
                    to_issue_id: r.edge.to,
                    conflicting_path_issue_ids: r.conflicting_path,
                    reason: v1::transfer_edge_quarantined::Reason::Cycle,
                })
                .collect(),
        };
        Ok(receipt)
    }
}

fn check_relationship_input(event: &RelationshipEventCase) -> Result<(), RelationshipError> {
    match event {
        RelationshipEventCase::TransferDecided(_) => Err(RelationshipError::InvalidEvent),
        RelationshipEventCase::Relocated(edge) if edge.previous_issue_id == edge.current_issue_id => {
            Err(RelationshipError::AlreadyExists)
        }
        RelationshipEventCase::RelatedAdded(edge) if edge.issue_id == edge.other_issue_id => {
            Err(RelationshipError::Cycle)
        }
        RelationshipEventCase::ChildPlaced(edge) if edge.before_issue_id.as_ref() == Some(&edge.child_issue_id) => {
            Err(RelationshipError::InvalidAnchor)
        }
        RelationshipEventCase::ChildPlaced(edge) if edge.child_issue_id == edge.parent_issue_id => {
            Err(RelationshipError::Cycle)
        }
        RelationshipEventCase::DependencyAdded(edge) if edge.blocked_issue_id == edge.blocker_issue_id => {
            Err(RelationshipError::Cycle)
        }
        _ => Ok(()),
    }
}

pub struct RelationshipCommand(RelationshipEventCase);

impl TryFrom<RelationshipEvent> for RelationshipCommand {
    type Error = RelationshipError;

    fn try_from(event: RelationshipEvent) -> Result<Self, Self::Error> {
        let change = event.event.ok_or(RelationshipError::InvalidEvent)?;
        check_relationship_input(&change)?;
        Ok(Self(change))
    }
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

    fn decide(state: Active<IssueGraph>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        GraphIndex::from(state.into_state()).check_graph(&command.0)?;
        Ok(Decision::event(RelationshipEvent {
            event: Some(command.0.clone()),
        }))
    }
}

impl StateSnapshot for IssueGraph {
    type Payload = state_v1::IssueGraphSnapshot;
}

impl SnapshotType for IssueGraph {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::IssueGraphSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for IssueGraph {
    type Error = <state_v1::IssueGraphSnapshot as SnapshotPayloadEncode>::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.0.encode()
    }
}

#[derive(Debug, Error)]
pub enum IssueGraphSnapshotDecodeError {
    #[error(transparent)]
    Protobuf(#[from] trogonai_board_proto::relationships::RelationshipStateSnapshotPayloadError),
    #[error(transparent)]
    Hierarchy(#[from] InconsistentHierarchyError),
}

impl SnapshotPayloadDecode for IssueGraph {
    type Error = IssueGraphSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let state = <state_v1::IssueGraphSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        Ok(Self::try_from(state)?)
    }
}

#[cfg(test)]
mod tests;
