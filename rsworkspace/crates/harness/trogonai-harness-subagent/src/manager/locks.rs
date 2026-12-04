//! Which records a change has to hold, and what they say about who may ask.
//!
//! A change to one child is never a change to one record. Moving a child moves
//! an edge in a tree that other calls are walking at the same time, so the whole
//! chain from the child up to its root is held for the length of the change, and
//! the decision about whether the change is allowed is read out of those held
//! records rather than out of anything read before them.
//!
//! The locks are taken in identifier order rather than in walk order. Two calls
//! working on overlapping chains would otherwise take the same two locks in
//! opposite orders and wait on each other forever.
//!
//! Every walk here is bounded twice: by [`MAX_ANCESTRY_DEPTH`], which says how
//! deep a real tree goes, and by the number of edges in hand, which catches a
//! chain that closed on itself between one read and the next.

use trogonai_harness_host::trace_log;

use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::SessionId;

use crate::command::RelationshipCommand;
use crate::communication::{Approval, ApprovalSubject, PreparedFingerprint};
use crate::control_store;
use crate::name::OperationId;

use super::failure::FailureCode;
use super::{MAX_ANCESTRY_DEPTH, Manager, TRACE_SCOPE};

/// Every control record a change touches, held and locked together.
pub(super) struct LockedSet<'a> {
    /// The held records, in the order their locks were taken.
    items: Vec<(
        SessionId,
        Box<dyn crate::scheduler_persistence::SchedulerTransaction + 'a>,
    )>,
}

impl<'a> LockedSet<'a> {
    /// Takes the lock on every one of those records, in the order given.
    ///
    /// Whatever is already held is released if one of the later ones will not
    /// be given, so a caller either holds all of them or none.
    ///
    /// # Errors
    ///
    /// Whichever [`FailureCode`] the first record that would not open or lock
    /// answers with.
    pub(super) async fn acquire(
        backend: &'a dyn crate::manager_persistence::ManagerPersistence,
        host: &SessionHost<'_>,
        ids: &[SessionId],
    ) -> Result<Self, FailureCode> {
        let mut held = Self { items: Vec::new() };
        for id in ids {
            let transaction = backend.lock(host, id).await?;
            held.items.push((id.clone(), transaction));
        }
        Ok(held)
    }

    /// The held record for that session, if it is one of the held ones.
    pub(super) fn find(
        &mut self,
        id: &SessionId,
    ) -> Option<&mut Box<dyn crate::scheduler_persistence::SchedulerTransaction + 'a>> {
        self.items.iter_mut().find(|item| item.0 == *id).map(|item| &mut item.1)
    }
}

/// Who each held record says its parent is.
///
/// Nothing else is on that struct, so the list is the value here.
pub(super) struct ParentEdge {
    /// The record this edge was read out of.
    pub(super) child_id: SessionId,
    /// Who that record says its parent is, when it says it has one.
    pub(super) parent_id: Option<SessionId>,
}

/// Reads the parent out of every held record.
///
/// This is the whole tree the decision is made against, and it is read only
/// once every lock in it is held, so no part of it can move while the rest is
/// being read.
///
/// # Errors
///
/// Whatever a held record refuses to be read as.
pub(super) async fn load_locked_graph(locked: &mut LockedSet<'_>) -> Result<Vec<ParentEdge>, control_store::LoadError> {
    let mut edges = Vec::with_capacity(locked.items.len());
    for (id, entry) in &mut locked.items {
        let record = entry.control().load_optional().await?;
        edges.push(ParentEdge {
            child_id: id.clone(),
            parent_id: record.and_then(|record| record.parent_id),
        });
    }
    Ok(edges)
}

/// Whether that child may be given that parent, going by the held records.
///
/// [`None`] when it may. The walk starts at the prospective parent and goes up:
/// reaching the child again is a loop, running past the number of edges in hand
/// is a loop the walk cannot see the start of, and running out of edges means
/// the tree moved between discovery and locking.
pub(super) fn validate_ancestry(
    edges: &[ParentEdge],
    child_id: &SessionId,
    parent_id: &SessionId,
) -> Option<FailureCode> {
    let mut cursor = Some(parent_id);
    let mut depth: usize = 0;
    while let Some(id) = cursor {
        if depth == MAX_ANCESTRY_DEPTH {
            return Some(FailureCode::GraphTooDeep);
        }
        if depth > edges.len() {
            return Some(FailureCode::RelationshipCycle);
        }
        depth += 1;
        if id == child_id {
            return Some(FailureCode::RelationshipCycle);
        }
        let Some(edge) = find_parent_edge(edges, id) else {
            return Some(FailureCode::GraphChanged);
        };
        cursor = edge.parent_id.as_ref();
    }
    None
}

/// The session at the top of the tree that parent hangs off.
///
/// [`None`] when the chain runs off the end of what is held, which is the tree
/// having moved rather than a tree with no root.
pub(super) fn relationship_root_id<'edges>(
    edges: &'edges [ParentEdge],
    parent_id: &'edges SessionId,
) -> Option<&'edges SessionId> {
    let mut current = parent_id;
    let mut depth: usize = 0;
    while depth <= edges.len() && depth < MAX_ANCESTRY_DEPTH {
        let edge = find_parent_edge(edges, current)?;
        let Some(next) = edge.parent_id.as_ref() else {
            return Some(current);
        };
        current = next;
        depth += 1;
    }
    None
}

/// Whether a caller may act on a child that is not its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetAuthorizationDecision {
    /// The caller is on the path from the target up to the root it claimed.
    Authorized,
    /// The target hangs off some other root, or off none.
    Unauthorized,
    /// The tree moved, so this is not a decision anybody should act on.
    GraphChanged,
}

/// Whether the caller is between the target and the root it claimed.
///
/// A chain that runs out of held edges before reaching the root is not the same
/// thing as a target that is genuinely detached: the first is a tree that moved
/// and the second is an answer, and telling them apart is what stops a lost race
/// from being reported as a refusal.
pub(super) fn target_authorization_decision(
    edges: &[ParentEdge],
    target_id: &SessionId,
    actor_id: &SessionId,
    root_id: &SessionId,
) -> TargetAuthorizationDecision {
    let mut cursor = Some(target_id);
    let mut actor_seen = false;
    let mut depth: usize = 0;
    while let Some(id) = cursor {
        if depth > edges.len() || depth == MAX_ANCESTRY_DEPTH {
            return TargetAuthorizationDecision::GraphChanged;
        }
        depth += 1;
        actor_seen = actor_seen || id == actor_id;
        if id == root_id {
            return if actor_seen {
                TargetAuthorizationDecision::Authorized
            } else {
                TargetAuthorizationDecision::Unauthorized
            };
        }
        let Some(edge) = find_parent_edge(edges, id) else {
            return TargetAuthorizationDecision::GraphChanged;
        };
        cursor = edge.parent_id.as_ref();
    }
    TargetAuthorizationDecision::Unauthorized
}

/// Whether that approval is an approval of exactly this change.
///
/// Every part of the request is checked against what was approved, and then the
/// digest of the request is checked against the digest that was approved, so an
/// approval cannot be carried across to a change that merely looks like the one
/// somebody answered.
pub(super) fn relationship_approval_matches(
    approval: &Approval,
    command: &RelationshipCommand,
    operation_id: &OperationId,
    parent_id: &SessionId,
    root_id: &SessionId,
) -> bool {
    let ApprovalSubject::Relationship(relationship) = &approval.subject else {
        return false;
    };
    if approval.child_id != command.id || approval.root_id != *root_id {
        return false;
    }
    if relationship.action() != command.action
        || relationship.prospective_parent_id() != parent_id
        || relationship.operation_id() != operation_id
    {
        return false;
    }
    approval.prepared_fingerprint
        == PreparedFingerprint::of_relationship(
            command.action,
            command.id.as_str(),
            parent_id.as_str(),
            operation_id.as_str(),
        )
}

/// Writes down that an approval was not marked spent.
///
/// The change itself has already committed by the time this can happen, so the
/// only thing left to do about it is say so.
pub(super) fn trace_relationship_approval_lag(
    host: &SessionHost<'_>,
    approval_id: &OperationId,
    operation_id: &OperationId,
    outcome: &str,
) {
    trace_log!(
        host.tracer,
        TRACE_SCOPE,
        "relationship approval projection lag approval_id={} operation_id={} outcome={}",
        approval_id.as_str(),
        operation_id.as_str(),
        outcome
    );
}

/// What the held records say that session's parent is.
pub(super) fn find_parent_edge<'edges>(edges: &'edges [ParentEdge], id: &SessionId) -> Option<&'edges ParentEdge> {
    edges.iter().find(|edge| edge.child_id == *id)
}

/// Adds that session to the list, unless the list already names it.
pub(super) fn append_unique_id(ids: &mut Vec<SessionId>, id: &SessionId) {
    if ids.contains(id) {
        return;
    }
    ids.push(id.clone());
}

impl Manager<'_> {
    /// Every record a change to that child's parent has to hold.
    ///
    /// The child itself, then everything from the prospective parent up to the
    /// root. The list is in walk order, so a caller that is going to lock it
    /// sorts it first.
    ///
    /// # Errors
    ///
    /// [`FailureCode::RelationshipCycle`] when the chain reaches a session it
    /// has already named, [`FailureCode::GraphTooDeep`] when it runs deeper than
    /// [`MAX_ANCESTRY_DEPTH`], and whatever a record along the way refuses to be
    /// read as.
    pub(super) async fn discover_relationship_lock_ids(
        &self,
        child_id: &SessionId,
        parent_id: &SessionId,
    ) -> Result<Vec<SessionId>, FailureCode> {
        let mut ids = Vec::new();
        append_unique_id(&mut ids, child_id);
        self.append_ancestry_lock_ids(&mut ids, parent_id).await?;
        Ok(ids)
    }

    /// Every record a read of that target has to hold.
    ///
    /// # Errors
    ///
    /// As [`Manager::discover_relationship_lock_ids`].
    pub(super) async fn discover_target_authorization_lock_ids(
        &self,
        target_id: &SessionId,
    ) -> Result<Vec<SessionId>, FailureCode> {
        let mut ids = Vec::new();
        self.append_ancestry_lock_ids(&mut ids, target_id).await?;
        Ok(ids)
    }

    /// Walks up from that session, naming everything on the way to the root.
    ///
    /// Nothing is locked yet, so what this reads may already be stale by the
    /// time the locks are taken. That is what the second walk over the held
    /// records is for; this one only has to name enough records for that walk to
    /// find what it needs.
    ///
    /// Nothing here can report it: a record that is not there reads as no record, which is what
    /// ends the walk.
    async fn append_ancestry_lock_ids(
        &self,
        ids: &mut Vec<SessionId>,
        start_id: &SessionId,
    ) -> Result<(), FailureCode> {
        let mut cursor = Some(start_id.clone());
        let mut depth: usize = 0;
        while let Some(id) = cursor {
            if depth == MAX_ANCESTRY_DEPTH {
                return Err(FailureCode::GraphTooDeep);
            }
            depth += 1;
            if ids.contains(&id) {
                return Err(FailureCode::RelationshipCycle);
            }
            append_unique_id(ids, &id);
            let mut scope = self.backend.read(&id).await?;
            let record = scope.control().load_optional().await?;
            cursor = record.and_then(|record| record.parent_id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
