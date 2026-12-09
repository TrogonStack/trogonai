//! Everything that changes a child, and getting the change written down once.
//!
//! A mutation here is three steps that never blur into each other. The record
//! is read under a lock, [`reduce`] decides what that record should become
//! without touching anything, and [`Manager::commit_decision`] writes the
//! answer. Nothing between those steps consults a store, which is what makes
//! the middle step replayable: given the same record and the same command, it
//! decides the same thing, whether it is deciding it for the first time or
//! working out what a crashed predecessor had already decided.
//!
//! Replay is the reason so much of this module is about operation ids rather
//! than about records. A caller that lost its answer asks again under the same
//! id, and the manager owes it the same receipt rather than a second change.
//! [`existing_operation`] is where that is worked out, and the fingerprints it
//! compares are what separate "the same ask twice" from "two different asks
//! under one name".
//!
//! The relationship commands carry a fourth concern the others do not: the
//! parent's index of its children is a second record, in a second place, and it
//! is published *before* the control record commits so that a crash leaves a
//! child findable rather than orphaned. Everything named `repair`, `rollback`
//! or `stale` below exists to put that projection back in step with the control
//! record once the commit has actually landed or actually not.

use trogonai_harness_host::trace_log;
use trogonai_harness_session::child_store::ChildStoreError;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::subagent_control::SubagentBootstrapError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::hash::ContentHasher;
use trogonai_harness_types::{SessionId, time::UnixMillis};

use super::failure::{Failure, FailureCode};
use super::locks::{
    LockedSet, load_locked_graph, relationship_approval_matches, relationship_root_id, target_authorization_decision,
    trace_relationship_approval_lag, validate_ancestry,
};
use super::{Context, Execution, Manager, RelationshipAuthorization, TRACE_SCOPE, TargetAuthorization, as_child};
use crate::command::{
    Command, ConfigureCommand, CreateCommand, LifecycleCommand, MessageCommand, RelationshipAction, RelationshipCommand,
};
use crate::communication::{
    ApprovalStatus, Delivery, DeliveryContent, DeliveryInput, DeliveryPayload, Ledger, MutationError,
};
use crate::communication_manager;
use crate::communication_store;
use crate::configuration::Configuration;
use crate::control_store::{self, Record};
use crate::event::{Event, EventKind};
use crate::fingerprint::{
    OperationFingerprint, OperationFingerprintInput, OperationRequestFingerprintInput, RequestFingerprint,
};
use crate::lifecycle::{LifecycleAction, Mode, State, next_lifecycle_state};
use crate::name::{OperationId, SubagentName};
use crate::operation::{
    BoundOperationIdentity, OperationIdentityAuthority, OperationIdentitySource, OperationReceipt, OutcomeCode,
    ReceiptIdentity,
};
use crate::queue::{QueueStatus, QueuedMessage};
use crate::text::CancellationReason;
use crate::work_events::{TransitionInput, append_at_revision};

mod constants;

use constants::{AUTHORIZED_ATTEMPTS, LIFECYCLE_CANCELLATION_REASON};

/// What the reducer decided should happen to a record.
///
/// The three arms are the whole vocabulary of a mutation: refuse it, hand back
/// what an earlier attempt already got, or write this record down and answer
/// with this receipt. The reducer never does any of the three; it only says
/// which one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Decision {
    /// Nothing should happen, for this reason.
    Reject(FailureCode),
    /// This already happened, and this is what it answered.
    Replay(OperationReceipt),
    /// This should happen.
    Commit {
        /// What the record should become.
        ///
        /// Boxed because a control record is far wider than the other arms and
        /// every rejected decision would otherwise carry that width.
        record: Box<Record>,
        /// What the caller should be told it did.
        receipt: OperationReceipt,
    },
}

/// What a record already says about the operation being asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ExistingOperation {
    /// Nothing, so this is the first time it has been asked.
    Absent,
    /// Something different was asked under that same name.
    Conflict,
    /// It was asked before, and the answer is no longer kept.
    Expired,
    /// It was asked before, and this was the answer.
    Replay(OperationReceipt),
}

/// The issuance domain a call may be replayed within, once it is believed.
///
/// An operation id either carries a domain or predates them. The two are not
/// interchangeable, and a call whose id and whose context disagree about which
/// it is has no trusted identity at all, so it does not reach this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrustedOperationIdentity {
    /// An id from before issuance domains, replayable until one closes it.
    Legacy,
    /// An id issued within a domain.
    Bound {
        /// Which domain, at which point in its life.
        identity: BoundOperationIdentity,
        /// Whether that domain's issuer has admitted this operation.
        admitted: bool,
    },
}

/// The three digests one command is recognized by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OperationFingerprints {
    /// What was asked for.
    request: RequestFingerprint,
    /// What the same ask would have hashed as before permission modes were
    /// configurable, where that question makes sense.
    legacy_request: Option<RequestFingerprint>,
    /// What was done about it.
    effect: OperationFingerprint,
}

/// What one milestone event says, without the event around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MilestoneView<'record> {
    /// Which operation reported it.
    operation_id: &'record OperationId,
    /// Which child got there.
    source_child_id: &'record SessionId,
    /// Who is being told.
    target_parent_id: &'record SessionId,
    /// Which queued turn it got there during.
    work_item_id: &'record OperationId,
    /// Which point was reached.
    name: &'record SubagentName,
    /// When it was reached.
    timestamp_ms: UnixMillis,
}

/// A refusal from a call that changes something, from anything convertible.
fn execute_failure(code: impl Into<FailureCode>) -> Failure {
    Failure::execute(code.into())
}

impl Manager<'_> {
    /// Does what the command asks, or says why it did not.
    ///
    /// # Errors
    ///
    /// [`Failure`] carries the reason, and whether asking again could land
    /// differently.
    pub async fn execute(
        &self,
        host: &SessionHost<'_>,
        command: &Command,
        context: &Context,
    ) -> Result<Execution, Failure> {
        match command {
            Command::Inspect(inspect) => self
                .inspect(host, inspect, context)
                .await
                .map(|inspection| Execution::Inspection(Box::new(inspection))),
            Command::Message(MessageCommand::Milestone { name }) => self
                .emit_milestone(host, command, name, context)
                .await
                .map(Execution::Receipt),
            Command::Message(MessageCommand::Send { id, content }) => {
                if let Some(receipt) = self.send_to_parent(host, command, id, content, context).await? {
                    return Ok(Execution::Receipt(receipt));
                }
                self.mutate_one(host, id, command, context, None)
                    .await
                    .map(Execution::Receipt)
            }
            Command::Create(_) => {
                let child_id = context
                    .created_child_id
                    .clone()
                    .ok_or_else(|| Failure::execute(FailureCode::SessionNotFound))?;
                self.mutate_create(host, &child_id, command, context)
                    .await
                    .map(Execution::Receipt)
            }
            Command::Relationship(relationship) => {
                if relationship.action == RelationshipAction::Detach {
                    return self
                        .mutate_detach(host, command, relationship, context)
                        .await
                        .map(Execution::Receipt);
                }
                self.mutate_relationship(host, command, relationship, context)
                    .await
                    .map(Execution::Receipt)
            }
            Command::Configure(ConfigureCommand { id, .. }) | Command::Lifecycle(LifecycleCommand { id, .. }) => self
                .mutate_one(host, id, command, context, None)
                .await
                .map(Execution::Receipt),
        }
    }

    /// Whether that child hangs directly off that parent, right now.
    ///
    /// Reads the canonical record rather than any listing built from it: a
    /// paged view of a tree is a presentation, and a presentation is not
    /// something to decide authority from.
    pub async fn is_direct_parent(&self, child_id: &SessionId, candidate_parent_id: &SessionId) -> bool {
        let Ok(mut capability) = self.backend.read(child_id).await else {
            return false;
        };
        let store = capability.control();
        let Ok(Some(record)) = store.load_optional().await else {
            return false;
        };
        record.parent_id.as_ref() == Some(candidate_parent_id)
    }

    /// Sends upwards instead, when the target turns out to be the caller's own
    /// parent.
    ///
    /// A child talking to its parent does not queue work on the parent: it
    /// appends to its own outbox, which is the record the parent reads. Answers
    /// `None` when this is not that case, and the ordinary path takes over.
    async fn send_to_parent(
        &self,
        host: &SessionHost<'_>,
        command: &Command,
        target_id: &SessionId,
        content: &str,
        context: &Context,
    ) -> Result<Option<OperationReceipt>, Failure> {
        let mut capability = match self.backend.lock(host, &context.actor_id).await {
            Ok(capability) => capability,
            Err(error) => {
                return match FailureCode::from(error) {
                    FailureCode::SessionNotFound => Ok(None),
                    code => Err(Failure::execute(code)),
                };
            }
        };
        let control = capability.control();

        let Some(child) = control.load_optional().await.map_err(execute_failure)? else {
            return Ok(None);
        };
        let Some(parent_id) = child.parent_id else {
            return Ok(None);
        };
        if parent_id != *target_id {
            return Ok(None);
        }
        let operation_id = context
            .operation_id
            .as_ref()
            .ok_or_else(|| Failure::execute(FailureCode::OperationIdRequired))?;
        let fingerprints =
            resolved_operation_fingerprints(command, context, target_id, None).map_err(Failure::execute)?;
        let payload = DeliveryContent::new(content)
            .map(DeliveryPayload::Message)
            .map_err(|_| Failure::execute(FailureCode::OperationConflict))?;

        let communications = capability.ledger();
        let mut ledger = communications
            .load_optional()
            .await
            .map_err(|_| Failure::execute(FailureCode::ControlRecordInvalid))?
            .unwrap_or_else(|| Ledger::new(context.actor_id.clone()));
        let appended = ledger
            .append_delivery(DeliveryInput {
                id: operation_id.clone(),
                source_id: context.actor_id.clone(),
                target_id: parent_id.clone(),
                work_id: None,
                operation_id: Some(operation_id.clone()),
                operation_identity_admitted: identity_admitted(context),
                timestamp_ms: context.timestamp_ms,
                payload,
            })
            .map_err(|error| Failure::execute(append_delivery_code(error)))?;
        if matches!(appended, crate::communication::AppendResult::Appended(_)) {
            communications
                .save(&ledger)
                .await
                .map_err(|error| Failure::execute(save_communications_code(&error)))?;
        }
        let delivery = find_delivery_by_sequence(ledger.deliveries(), appended.sequence())
            .ok_or_else(|| Failure::execute(FailureCode::ControlRecordInvalid))?;
        let receipt = make_receipt(
            operation_id,
            &fingerprints,
            OutcomeCode::MessageQueued,
            &parent_id,
            delivery.revision,
            delivery.sequence,
        );
        drop(capability);
        Ok(Some(receipt))
    }

    /// Records that a child reached a point it said it would reach.
    async fn emit_milestone(
        &self,
        host: &SessionHost<'_>,
        command: &Command,
        name: &SubagentName,
        context: &Context,
    ) -> Result<OperationReceipt, Failure> {
        let operation_id = context
            .operation_id
            .clone()
            .ok_or_else(|| Failure::execute(FailureCode::OperationIdRequired))?;
        let mut capability = self
            .backend
            .lock(host, &context.actor_id)
            .await
            .map_err(execute_failure)?;
        let control = capability.control();

        let current = control
            .load_optional()
            .await
            .map_err(execute_failure)?
            .ok_or_else(|| Failure::execute(FailureCode::InvalidMilestoneCaller))?;

        let communications = capability.ledger();
        let mut ledger = communications
            .load_optional()
            .await
            .map_err(|_| Failure::execute(FailureCode::ControlRecordInvalid))?
            .unwrap_or_else(|| Ledger::new(context.actor_id.clone()));
        let decision = reduce_milestone(&current, &ledger, command, name, context, &operation_id);

        let control = capability.control();
        let receipt = self.commit_decision(control, decision).await?;
        let observed = control
            .load()
            .await
            .map_err(|_| Failure::execute(FailureCode::ControlRecordInvalid))?;

        let event = milestone_event_for_receipt(&observed, &receipt)
            .or_else(|| find_milestone_event(&observed.events, name, None))
            .ok_or_else(|| Failure::execute(FailureCode::ControlRecordInvalid))?;
        ledger
            .append_delivery(DeliveryInput {
                id: event.operation_id.clone(),
                source_id: event.source_child_id.clone(),
                target_id: event.target_parent_id.clone(),
                work_id: Some(event.work_item_id.clone()),
                operation_id: Some(event.operation_id.clone()),
                operation_identity_admitted: identity_admitted(context),
                timestamp_ms: event.timestamp_ms,
                payload: DeliveryPayload::Milestone(event.name.clone()),
            })
            .map_err(|error| {
                Failure::execute(match error {
                    MutationError::CapacityExceeded => FailureCode::CommunicationCapacityExceeded,
                    _ => FailureCode::ControlRecordInvalid,
                })
            })?;
        let communications = capability.ledger();
        communications
            .save(&ledger)
            .await
            .map_err(|error| Failure::execute(save_communications_code(&error)))?;
        drop(capability);
        Ok(receipt)
    }

    /// Changes one child, under whatever authority the caller was given.
    async fn mutate_one(
        &self,
        host: &SessionHost<'_>,
        target_id: &SessionId,
        command: &Command,
        context: &Context,
        bootstrap: Option<&Configuration>,
    ) -> Result<OperationReceipt, Failure> {
        match &context.target_authorization {
            TargetAuthorization::None => {
                self.mutate_one_unrestricted(host, target_id, command, context, bootstrap)
                    .await
            }
            TargetAuthorization::AttachedToRoot(root_id) => {
                for _ in 0..AUTHORIZED_ATTEMPTS {
                    if let Some(receipt) = self
                        .mutate_one_authorized_attempt(host, target_id, command, context, bootstrap, root_id)
                        .await?
                    {
                        return Ok(receipt);
                    }
                }
                Err(Failure::execute(FailureCode::GraphChanged))
            }
        }
    }

    /// Changes one child the caller already owns, holding only that child.
    async fn mutate_one_unrestricted(
        &self,
        host: &SessionHost<'_>,
        target_id: &SessionId,
        command: &Command,
        context: &Context,
        bootstrap: Option<&Configuration>,
    ) -> Result<OperationReceipt, Failure> {
        let mut capability = self.backend.lock(host, target_id).await.map_err(execute_failure)?;
        let store = capability.control();

        let current = store.load_optional().await.map_err(execute_failure)?;

        let decision = reduce(current.as_ref(), command, context, target_id, bootstrap);
        preflight_message_commit(capability.as_mut(), target_id, command, &decision).await?;

        let mut projection_root = None;
        if let Decision::Commit { record, .. } = &decision
            && let Some(parent) = &record.parent_id
        {
            projection_root = self
                .discover_relationship_lock_ids(target_id, parent)
                .await
                .ok()
                .and_then(|ids| ids.last().cloned());
        }

        let store = capability.control();
        let receipt = self.commit_decision(store, decision).await?;
        reconcile_lifecycle_cancellation_locked(host, capability.as_mut(), target_id, command).await;
        drop(capability);
        if let Some(root) = projection_root {
            self.bump_relationship_root(host, &root, target_id).await;
        }
        Ok(receipt)
    }

    /// Changes one child of a tree the caller is allowed to reach into.
    ///
    /// Holds the whole ancestry so the answer to "may this caller touch this
    /// child" cannot change between being asked and being acted on. Answers
    /// `None` when the tree moved while the locks were being taken, which is
    /// the caller's cue to look again.
    async fn mutate_one_authorized_attempt(
        &self,
        host: &SessionHost<'_>,
        target_id: &SessionId,
        command: &Command,
        context: &Context,
        bootstrap: Option<&Configuration>,
        root_id: &SessionId,
    ) -> Result<Option<OperationReceipt>, Failure> {
        let mut lock_ids = self
            .discover_target_authorization_lock_ids(target_id)
            .await
            .map_err(Failure::execute)?;
        lock_ids.sort_unstable();
        let mut locked = LockedSet::acquire(self.backend, host, &lock_ids)
            .await
            .map_err(Failure::execute)?;
        let edges = load_locked_graph(&mut locked).await.map_err(execute_failure)?;
        match target_authorization_decision(&edges, target_id, &context.actor_id, root_id) {
            super::locks::TargetAuthorizationDecision::Authorized => {}
            super::locks::TargetAuthorizationDecision::Unauthorized => {
                return Err(Failure::execute(FailureCode::ChildUnavailable));
            }
            super::locks::TargetAuthorizationDecision::GraphChanged => return Ok(None),
        }
        let projection_root = relationship_root_id(&edges, target_id).cloned();

        let target = locked
            .find(target_id)
            .ok_or_else(|| Failure::execute(FailureCode::GraphChanged))?;
        let store = target.control();
        let current = store.load_optional().await.map_err(execute_failure)?;

        let decision = reduce(current.as_ref(), command, context, target_id, bootstrap);
        preflight_message_commit(target.as_mut(), target_id, command, &decision).await?;
        let projection_root = matches!(decision, Decision::Commit { .. })
            .then_some(projection_root)
            .flatten();

        let store = target.control();
        let receipt = self.commit_decision(store, decision).await?;
        reconcile_lifecycle_cancellation_locked(host, target.as_mut(), target_id, command).await;
        drop(locked);
        if let Some(root) = projection_root {
            self.bump_relationship_root(host, &root, target_id).await;
        }
        Ok(Some(receipt))
    }

    /// Brings a child into being under the caller.
    ///
    /// The parent's index is written before the control record, so a crash
    /// between the two leaves a child that can be found and cleaned up rather
    /// than one nothing points at.
    async fn mutate_create(
        &self,
        host: &SessionHost<'_>,
        target_id: &SessionId,
        command: &Command,
        context: &Context,
    ) -> Result<OperationReceipt, Failure> {
        let mut capability = self.backend.lock(host, target_id).await.map_err(execute_failure)?;
        let store = capability.control();

        let current = store.load_optional().await.map_err(execute_failure)?;

        let decision = reduce(current.as_ref(), command, context, target_id, None);
        let parent_id = match &decision {
            Decision::Commit { record, .. } => record.parent_id.clone(),
            Decision::Replay(_) => current.as_ref().and_then(|record| record.parent_id.clone()),
            Decision::Reject(_) => None,
        };
        if let Some(parent) = &parent_id {
            let ancestry = self
                .discover_relationship_lock_ids(target_id, parent)
                .await
                .map_err(Failure::execute)?;
            let Some(root) = ancestry.last() else {
                return Err(Failure::execute(FailureCode::StoreFailure));
            };
            let indexed = self
                .backend
                .relationships(parent)
                .ensure_child(&as_child(target_id), host)
                .await
                .map_err(execute_failure)?;
            if indexed.changed && root != parent {
                self.backend
                    .relationships(root)
                    .bump_generation(host)
                    .await
                    .map_err(execute_failure)?;
            }
        }

        let store = capability.control();
        let outcome = self.commit_decision(store, decision).await;
        let answer = match outcome {
            Err(failure) => {
                if let Some(parent) = &parent_id {
                    self.rollback_prepublished_relationship_if_uncommitted(host, store, parent, target_id)
                        .await?;
                }
                Err(failure)
            }
            Ok(receipt) => {
                if parent_id.is_some() {
                    self.invalidate_resumable_index(host, target_id).await?;
                }
                Ok(receipt)
            }
        };
        drop(capability);
        answer
    }

    /// Moves a child under a parent, or from one parent to another.
    async fn mutate_relationship(
        &self,
        host: &SessionHost<'_>,
        command: &Command,
        relationship: &RelationshipCommand,
        context: &Context,
    ) -> Result<OperationReceipt, Failure> {
        if let Some(receipt) = self
            .probe_relationship_replay(host, command, relationship, context)
            .await?
        {
            return Ok(receipt);
        }
        if context.relationship_authorization == RelationshipAuthorization::None {
            return Err(Failure::execute(FailureCode::RelationshipAuthorizationRequired));
        }
        let parent_id = match relationship.action {
            RelationshipAction::Attach => relationship
                .parent_id
                .clone()
                .unwrap_or_else(|| context.actor_id.clone()),
            RelationshipAction::Detach => self
                .read_canonical_parent(&relationship.id)
                .await
                .ok_or_else(|| Failure::execute(FailureCode::RelationshipMissingParent))?,
            RelationshipAction::Reparent => relationship
                .parent_id
                .clone()
                .ok_or_else(|| Failure::execute(FailureCode::RelationshipMissingParent))?,
        };
        let bootstrap = if relationship.action == RelationshipAction::Attach {
            Some(
                self.load_bootstrap_configuration(&relationship.id)
                    .await
                    .map_err(Failure::execute)?,
            )
        } else {
            None
        };

        let mut lock_ids = self
            .discover_relationship_lock_ids(&relationship.id, &parent_id)
            .await
            .map_err(Failure::execute)?;
        lock_ids.sort_unstable();
        let mut locked = LockedSet::acquire(self.backend, host, &lock_ids)
            .await
            .map_err(Failure::execute)?;
        let edges = load_locked_graph(&mut locked).await.map_err(execute_failure)?;
        if let Some(code) = validate_ancestry(&edges, &relationship.id, &parent_id) {
            return Err(Failure::execute(code));
        }
        let operation_id = context
            .operation_id
            .clone()
            .ok_or_else(|| Failure::execute(FailureCode::OperationIdRequired))?;

        let target = locked
            .find(&relationship.id)
            .ok_or_else(|| Failure::execute(FailureCode::GraphChanged))?;
        if let RelationshipAuthorization::Approval(approval_id) = &context.relationship_authorization {
            let root_id =
                relationship_root_id(&edges, &parent_id).ok_or_else(|| Failure::execute(FailureCode::GraphChanged))?;
            validate_relationship_approval_locked(
                target.as_mut(),
                relationship,
                &operation_id,
                &parent_id,
                root_id,
                approval_id,
            )
            .await
            .map_err(Failure::execute)?;
        }

        let store = target.control();
        let current = store.load_optional().await.map_err(execute_failure)?;
        let decision = reduce(current.as_ref(), command, context, &relationship.id, bootstrap.as_ref());
        let previous_parent = current.as_ref().and_then(|record| record.parent_id.clone());
        let next_parent = match &decision {
            Decision::Commit { record, .. } => record.parent_id.clone(),
            Decision::Replay(_) => current.as_ref().and_then(|record| record.parent_id.clone()),
            Decision::Reject(_) => None,
        };
        let next_root = next_parent
            .as_ref()
            .and_then(|parent| relationship_root_id(&edges, parent))
            .cloned();
        let previous_root = previous_parent
            .as_ref()
            .and_then(|parent| relationship_root_id(&edges, parent))
            .cloned();
        let relationship_changes = matches!(decision, Decision::Commit { .. });

        if let Some(parent) = &next_parent {
            self.backend
                .relationships(parent)
                .ensure_child(&as_child(&relationship.id), host)
                .await
                .map_err(execute_failure)?;
        }
        let mut bumped_root = None;
        if relationship_changes
            && let Some(root) = &next_root
            && next_parent.as_ref() != Some(root)
        {
            self.backend
                .relationships(root)
                .bump_generation(host)
                .await
                .map_err(execute_failure)?;
            bumped_root = Some(root.clone());
        }
        if relationship_changes
            && let Some(root) = &previous_root
            && let Some(parent) = &previous_parent
        {
            let edge_changes = next_parent.as_ref() != Some(parent);
            let already_bumped = bumped_root.as_ref() == Some(root);
            if edge_changes && root != parent && !already_bumped {
                self.backend
                    .relationships(root)
                    .bump_generation(host)
                    .await
                    .map_err(execute_failure)?;
            }
        }

        let store = target.control();
        let outcome = self.commit_decision(store, decision).await;
        let receipt = match outcome {
            Ok(receipt) => {
                let committed = store
                    .load_optional()
                    .await
                    .map_err(|error| relationship_projection_repair_failure(host, &relationship.id, error.name()))?;
                let record = committed.ok_or_else(|| Failure::execute(FailureCode::ControlCommitIndeterminate))?;
                self.repair_committed_relationship_projection(host, &relationship.id, &record, &receipt)
                    .await?;
                receipt
            }
            Err(failure) => {
                if let Some(parent) = &next_parent {
                    self.rollback_prepublished_relationship_if_uncommitted(host, store, parent, &relationship.id)
                        .await?;
                }
                return Err(failure);
            }
        };
        if let RelationshipAuthorization::Approval(approval_id) = &context.relationship_authorization {
            consume_relationship_approval_locked(
                host,
                target.as_mut(),
                &relationship.id,
                approval_id,
                &operation_id,
                context.timestamp_ms,
            )
            .await;
        }
        Ok(receipt)
    }

    /// Takes a child out from under its parent.
    ///
    /// The ordinary mutation path does the record; what is left afterwards is
    /// the parent's index, which still lists a child that is no longer there.
    async fn mutate_detach(
        &self,
        host: &SessionHost<'_>,
        command: &Command,
        relationship: &RelationshipCommand,
        context: &Context,
    ) -> Result<OperationReceipt, Failure> {
        let child_id = &relationship.id;
        let previous_parent = self.read_canonical_parent(child_id).await;
        let mut previous_root = None;
        if let Some(parent) = &previous_parent {
            previous_root = self
                .discover_relationship_lock_ids(child_id, parent)
                .await
                .ok()
                .and_then(|ids| ids.last().cloned());
        }

        let receipt = self.mutate_one(host, child_id, command, context, None).await?;

        let mut capability = self
            .backend
            .lock(host, child_id)
            .await
            .map_err(|error| relationship_projection_repair_failure(host, child_id, &error.to_string()))?;
        let store = capability.control();

        let committed = store
            .load_optional()
            .await
            .map_err(|error| relationship_projection_repair_failure(host, child_id, error.name()))?;
        let record = committed.ok_or_else(|| Failure::execute(FailureCode::ControlCommitIndeterminate))?;
        self.repair_committed_relationship_projection(host, child_id, &record, &receipt)
            .await?;
        drop(capability);

        if let Some(parent) = &previous_parent
            && let Some(root) = &previous_root
            && root != parent
        {
            self.bump_relationship_root(host, root, child_id).await;
        }
        Ok(receipt)
    }

    /// Whose child that is according to its own record, and nothing else.
    ///
    /// Every way of not finding out is the same answer: nobody's.
    async fn read_canonical_parent(&self, child_id: &SessionId) -> Option<SessionId> {
        let mut capability = self.backend.read(child_id).await.ok()?;
        let store = capability.control();
        store.load_optional().await.ok()??.parent_id
    }

    /// Answers a relationship command that has already been carried out.
    ///
    /// A caller that lost the answer asks again under the same operation id.
    /// The record still holds the receipt, so the answer is that receipt and
    /// not a second move. Answers `None` when this is a first ask.
    async fn probe_relationship_replay(
        &self,
        host: &SessionHost<'_>,
        command: &Command,
        relationship: &RelationshipCommand,
        context: &Context,
    ) -> Result<Option<OperationReceipt>, Failure> {
        let operation_id = context
            .operation_id
            .clone()
            .ok_or_else(|| Failure::execute(FailureCode::OperationIdRequired))?;
        let mut capability = self
            .backend
            .lock(host, &relationship.id)
            .await
            .map_err(execute_failure)?;
        let store = capability.control();

        let current = store.load_optional().await.map_err(execute_failure)?;

        let request_fingerprint = resolved_operation_fingerprints(command, context, &relationship.id, None)
            .map_err(Failure::execute)?
            .request;
        let identity = trusted_operation_identity(&operation_id, context)
            .ok_or_else(|| Failure::execute(FailureCode::InvalidOperationId))?;
        let answer = match existing_operation(current.as_ref(), &operation_id, request_fingerprint, None, identity) {
            ExistingOperation::Absent => None,
            ExistingOperation::Conflict => {
                return Err(Failure::execute(FailureCode::OperationConflict));
            }
            ExistingOperation::Expired => {
                return Err(Failure::execute(FailureCode::OperationReplayExpired));
            }
            ExistingOperation::Replay(receipt) => {
                let record = current
                    .as_ref()
                    .ok_or_else(|| Failure::execute(FailureCode::ControlCommitIndeterminate))?;
                self.repair_committed_relationship_projection(host, &relationship.id, record, &receipt)
                    .await?;
                if let RelationshipAuthorization::Approval(approval_id) = &context.relationship_authorization {
                    consume_relationship_approval_locked(
                        host,
                        capability.as_mut(),
                        &relationship.id,
                        approval_id,
                        &operation_id,
                        context.timestamp_ms,
                    )
                    .await;
                }
                Some(receipt)
            }
        };
        drop(capability);
        Ok(answer)
    }

    /// Writes down what the reducer decided, exactly once.
    ///
    /// A save whose landing cannot be told apart from a crash is re-read rather
    /// than retried blindly: if the record already carries this receipt the
    /// write went through, and if it does not the same record is written again.
    async fn commit_decision(
        &self,
        store: &mut dyn crate::scheduler_persistence::ControlRecords,
        decision: Decision,
    ) -> Result<OperationReceipt, Failure> {
        match decision {
            Decision::Reject(code) => Err(Failure::execute(code)),
            Decision::Replay(receipt) => Ok(receipt),
            Decision::Commit { mut record, receipt } => {
                control_store::prepare_for_save(&mut record)
                    .map_err(|_| Failure::execute(FailureCode::ControlRecordTooLarge))?;
                if let Err(error) = store.save(&record).await {
                    if !matches!(
                        error,
                        control_store::SaveError::Child(ChildStoreError::CommitIndeterminate)
                    ) {
                        return Err(execute_failure(error));
                    }
                    let observed = store
                        .load()
                        .await
                        .map_err(|_| Failure::execute(FailureCode::ControlCommitIndeterminate))?;
                    if !record_contains_receipt(&observed, &receipt) {
                        return Err(Failure::execute(FailureCode::ControlCommitIndeterminate));
                    }
                    store.save(&record).await.map_err(execute_failure)?;
                }
                if let Some(publisher) = self.options.publisher {
                    publisher.publish(&record);
                }
                Ok(receipt)
            }
        }
    }

    /// What a child that has never been configured starts out as.
    async fn load_bootstrap_configuration(&self, session_id: &SessionId) -> Result<Configuration, FailureCode> {
        let metadata = self.backend.bootstrap(session_id).await.map_err(|error| match error {
            SubagentBootstrapError::Open(SessionOpenError::NotFound) | SubagentBootstrapError::Candidate(_) => {
                FailureCode::SessionNotFound
            }
            SubagentBootstrapError::Open(SessionOpenError::PathUnsafe | SessionOpenError::PermissionsUnsupported) => {
                FailureCode::ControlPathUnsafe
            }
            _ => FailureCode::StoreFailure,
        })?;
        let name = SubagentName::new(metadata.name).map_err(|_| FailureCode::StoreFailure)?;
        Ok(Configuration {
            model: Some(metadata.preferences.model),
            effort: Some(metadata.preferences.effort),
            ..Configuration::new(name)
        })
    }

    /// Bumps a root's generation so listings notice the tree moved.
    ///
    /// A generation that did not get bumped costs a stale listing and nothing
    /// else, so this is traced rather than failed.
    async fn bump_relationship_root(&self, host: &SessionHost<'_>, root_id: &SessionId, child_id: &SessionId) {
        if let Err(error) = self.backend.relationships(root_id).bump_generation(host).await {
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "relationship root generation update deferred root_id={} child_id={} outcome={}",
                root_id.as_str(),
                child_id.as_str(),
                error
            );
        }
    }

    /// Sets the resumable-session listing aside so it is rebuilt.
    async fn invalidate_resumable_index(&self, host: &SessionHost<'_>, target_id: &SessionId) -> Result<(), Failure> {
        self.backend
            .invalidate(host)
            .await
            .map_err(|error| relationship_projection_repair_failure(host, target_id, &error.to_string()))
    }

    /// Puts the parent indexes back in step with a relationship that landed.
    ///
    /// The record is the truth; every index that disagrees with it is fixed
    /// from it. Every parent this child has ever hung off is walked, because a
    /// crash may have left the child listed under more than one of them.
    async fn repair_committed_relationship_projection(
        &self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        record: &Record,
        receipt: &OperationReceipt,
    ) -> Result<(), Failure> {
        let event = event_for_sequence(record, receipt.event_sequence)
            .ok_or_else(|| Failure::execute(FailureCode::ControlCommitIndeterminate))?;
        if !matches!(event.kind, EventKind::RelationshipChanged { .. }) {
            return Err(Failure::execute(FailureCode::ControlCommitIndeterminate));
        }
        if let Some(parent) = &record.parent_id {
            self.backend
                .relationships(parent)
                .ensure_child(&as_child(child_id), host)
                .await
                .map_err(|error| relationship_projection_repair_failure(host, child_id, &error.to_string()))?;
        }
        for candidate in &record.events {
            let EventKind::RelationshipChanged {
                previous_parent_id,
                parent_id,
            } = &candidate.kind
            else {
                continue;
            };
            if let Some(parent) = parent_id {
                self.remove_stale_relationship_projection(host, child_id, record.parent_id.as_ref(), parent)
                    .await?;
            }
            if let Some(previous) = previous_parent_id {
                self.remove_stale_relationship_projection(host, child_id, record.parent_id.as_ref(), previous)
                    .await?;
            }
        }
        self.invalidate_resumable_index(host, child_id).await
    }

    /// Takes a child out of a parent index it no longer belongs in.
    async fn remove_stale_relationship_projection(
        &self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        current_parent: Option<&SessionId>,
        candidate_parent: &SessionId,
    ) -> Result<(), Failure> {
        if current_parent == Some(candidate_parent) {
            return Ok(());
        }
        match self
            .backend
            .relationships(candidate_parent)
            .remove_child(&as_child(child_id), host)
            .await
        {
            Ok(_) | Err(crate::relationship_index::IndexError::SessionNotFound) => Ok(()),
            Err(error) => Err(relationship_projection_repair_failure(
                host,
                child_id,
                &error.to_string(),
            )),
        }
    }

    /// Unpublishes a relationship whose control record never committed.
    pub async fn rollback_prepublished_relationship_if_uncommitted(
        &self,
        host: &SessionHost<'_>,
        store: &mut dyn crate::scheduler_persistence::ControlRecords,
        parent_id: &SessionId,
        child_id: &SessionId,
    ) -> Result<(), Failure> {
        let observed = store
            .load_optional()
            .await
            .map_err(|error| relationship_projection_repair_failure(host, child_id, error.name()))?;
        let committed = observed
            .and_then(|record| record.parent_id)
            .is_some_and(|canonical| canonical == *parent_id);
        if committed {
            return Ok(());
        }
        let removed = match self
            .backend
            .relationships(parent_id)
            .remove_child(&as_child(child_id), host)
            .await
        {
            Ok(removed) => removed,
            Err(crate::relationship_index::IndexError::SessionNotFound) => return Ok(()),
            Err(error) => {
                return Err(relationship_projection_repair_failure(
                    host,
                    child_id,
                    &error.to_string(),
                ));
            }
        };
        if !removed {
            return Ok(());
        }
        self.invalidate_resumable_index(host, child_id).await
    }
}

/// Whether the caller was admitted under the domain its operation id names.
fn identity_admitted(context: &Context) -> bool {
    context.operation_identity.is_some_and(|identity| identity.admitted)
}

/// What appending to a child's outbox refused with.
fn append_delivery_code(error: MutationError) -> FailureCode {
    match error {
        MutationError::InvalidDelivery => FailureCode::OperationConflict,
        MutationError::ReplayExpired => FailureCode::OperationReplayExpired,
        MutationError::CapacityExceeded => FailureCode::CommunicationCapacityExceeded,
        _ => FailureCode::ControlRecordInvalid,
    }
}

/// What filing a child's outbox refused with.
fn save_communications_code(error: &communication_store::SaveError) -> FailureCode {
    match error {
        communication_store::SaveError::CapacityExceeded => FailureCode::CommunicationCapacityExceeded,
        communication_store::SaveError::Child(ChildStoreError::CommitIndeterminate) => {
            FailureCode::ControlCommitIndeterminate
        }
        _ => FailureCode::ControlRecordInvalid,
    }
}

/// Reads the child's outbox before its control record is written.
///
/// Nothing is done with what comes back. The point is the reading: a message
/// queued against a child whose outbox will not load is a change that cannot be
/// reported, so it is refused before it is committed rather than after.
async fn preflight_message_commit(
    capability: &mut dyn crate::scheduler_persistence::SchedulerTransaction,
    _target_id: &SessionId,
    command: &Command,
    decision: &Decision,
) -> Result<(), Failure> {
    if !matches!(decision, Decision::Commit { .. }) || !matches!(command, Command::Message(MessageCommand::Send { .. }))
    {
        return Ok(());
    }
    capability.ledger().load_optional().await.map(|_| ()).map_err(|error| {
        Failure::execute(match error {
            communication_store::LoadError::Invalid | communication_store::LoadError::UnsupportedSchema(_) => {
                FailureCode::ControlRecordInvalid
            }
            communication_store::LoadError::TooLarge => FailureCode::ControlRecordTooLarge,
            communication_store::LoadError::Child(
                ChildStoreError::PathUnsafe | ChildStoreError::PermissionsUnsupported,
            ) => FailureCode::ControlPathUnsafe,
            _ => FailureCode::StoreFailure,
        })
    })
}

/// Answers the child's outbox for work a cancellation just ended.
///
/// Called with the child's lock still held, which is why it is here rather than
/// left to whatever reads the record next: a cancelled turn and the message
/// saying so have to land under the same lock or a reader sees one without the
/// other. A failure is traced, because the reconciliation is catch-up work that
/// the next pass will do again.
async fn reconcile_lifecycle_cancellation_locked(
    host: &SessionHost<'_>,
    capability: &mut dyn crate::scheduler_persistence::SchedulerTransaction,
    target_id: &SessionId,
    command: &Command,
) {
    let Command::Lifecycle(lifecycle) = command else {
        return;
    };
    if lifecycle.action != LifecycleAction::Cancel {
        return;
    }
    let record = match capability.control().load().await {
        Ok(record) => record,
        Err(error) => {
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "terminal reconciliation deferred child_id={} outcome={}",
                target_id.as_str(),
                error.name()
            );
            return;
        }
    };
    let communications = capability.ledger();
    if let Err(error) = communication_manager::reconcile_terminals_locked(communications, &record, host.tracer).await {
        trace_log!(
            host.tracer,
            TRACE_SCOPE,
            "terminal reconciliation deferred child_id={} outcome={}",
            target_id.as_str(),
            error
        );
    }
}

/// Whether the approval the caller holds is one that authorizes this move.
async fn validate_relationship_approval_locked(
    capability: &mut dyn crate::scheduler_persistence::SchedulerTransaction,
    command: &RelationshipCommand,
    operation_id: &OperationId,
    parent_id: &SessionId,
    root_id: &SessionId,
    approval_id: &OperationId,
) -> Result<(), FailureCode> {
    let ledger = capability.ledger().load().await.map_err(|error| match error {
        communication_store::LoadError::NotFound => FailureCode::RelationshipAuthorizationRequired,
        communication_store::LoadError::Invalid
        | communication_store::LoadError::UnsupportedSchema(_)
        | communication_store::LoadError::TooLarge => FailureCode::ControlRecordInvalid,
        communication_store::LoadError::Child(_) => FailureCode::StoreFailure,
    })?;
    let approval = ledger
        .approvals()
        .iter()
        .find(|candidate| candidate.id == *approval_id)
        .ok_or(FailureCode::RelationshipAuthorizationRequired)?;
    if !relationship_approval_matches(approval, command, operation_id, parent_id, root_id) {
        return Err(FailureCode::OperationConflict);
    }
    match approval.status() {
        ApprovalStatus::AllowedOnce => Ok(()),
        ApprovalStatus::Pending => Err(FailureCode::RelationshipAuthorizationRequired),
        _ => Err(FailureCode::OperationConflict),
    }
}

/// Marks the approval that authorized this move as spent.
///
/// An approval that stays live after the move it authorized would authorize the
/// next one too. Every way of failing to spend it is traced rather than failed:
/// the move has already committed, and refusing it now would tell the caller
/// something untrue.
async fn consume_relationship_approval_locked(
    host: &SessionHost<'_>,
    capability: &mut dyn crate::scheduler_persistence::SchedulerTransaction,
    _child_id: &SessionId,
    approval_id: &OperationId,
    operation_id: &OperationId,
    timestamp_ms: UnixMillis,
) {
    let store = capability.ledger();
    let mut ledger = match store.load().await {
        Ok(ledger) => ledger,
        Err(error) => {
            trace_relationship_approval_lag(host, approval_id, operation_id, error.name());
            return;
        }
    };
    let Some(approval) = ledger.approvals().iter().find(|candidate| candidate.id == *approval_id) else {
        trace_relationship_approval_lag(host, approval_id, operation_id, "ApprovalMissing");
        return;
    };
    let Some(relationship) = approval.subject.relationship() else {
        trace_relationship_approval_lag(host, approval_id, operation_id, "ApprovalIdentityMismatch");
        return;
    };
    if relationship.operation_id() != operation_id {
        trace_relationship_approval_lag(host, approval_id, operation_id, "ApprovalIdentityMismatch");
        return;
    }
    match approval.status() {
        ApprovalStatus::Consumed => return,
        ApprovalStatus::AllowedOnce => {}
        _ => {
            trace_relationship_approval_lag(host, approval_id, operation_id, "ApprovalNotConsumable");
            return;
        }
    }
    if ledger.consume_approval(approval_id, timestamp_ms).is_err() {
        trace_relationship_approval_lag(host, approval_id, operation_id, "GenerationExhausted");
        return;
    }
    let Err(error) = store.save(&ledger).await else {
        return;
    };
    if matches!(
        error,
        communication_store::SaveError::Child(ChildStoreError::CommitIndeterminate)
    ) {
        match store.load().await {
            Ok(observed) => {
                let stored = observed
                    .approvals()
                    .iter()
                    .find(|candidate| candidate.id == *approval_id)
                    .map(super::super::communication::Approval::status);
                if stored == Some(ApprovalStatus::Consumed) {
                    return;
                }
            }
            Err(load_error) => {
                trace_relationship_approval_lag(host, approval_id, operation_id, load_error.name());
                return;
            }
        }
    }
    trace_relationship_approval_lag(host, approval_id, operation_id, error.name());
}

/// Says a projection is behind its record, and refuses the call that noticed.
fn relationship_projection_repair_failure(host: &SessionHost<'_>, child_id: &SessionId, outcome: &str) -> Failure {
    trace_log!(
        host.tracer,
        TRACE_SCOPE,
        "relationship projection repair pending child_id={} outcome={}",
        child_id.as_str(),
        outcome
    );
    Failure::execute(FailureCode::ControlCommitIndeterminate)
}

/// Whether a record that was read back carries the receipt just written.
fn record_contains_receipt(record: &Record, expected: &OperationReceipt) -> bool {
    record.generation == expected.generation
        && record
            .operations
            .iter()
            .find(|operation| operation.id == expected.id)
            .is_some_and(|operation| operation == expected)
}

/// Works out what should happen, without doing any of it.
fn reduce(
    current: Option<&Record>,
    command: &Command,
    context: &Context,
    target_id: &SessionId,
    bootstrap: Option<&Configuration>,
) -> Decision {
    let Some(operation_id) = context.operation_id.clone() else {
        return Decision::Reject(FailureCode::OperationIdRequired);
    };
    let Some(identity) = trusted_operation_identity(&operation_id, context) else {
        return Decision::Reject(FailureCode::InvalidOperationId);
    };
    let fingerprints = match resolved_operation_fingerprints(command, context, target_id, bootstrap) {
        Ok(fingerprints) => fingerprints,
        Err(code) => return Decision::Reject(code),
    };
    match existing_operation(
        current,
        &operation_id,
        fingerprints.request,
        fingerprints.legacy_request,
        identity,
    ) {
        ExistingOperation::Absent => {}
        ExistingOperation::Conflict => return Decision::Reject(FailureCode::OperationConflict),
        ExistingOperation::Expired => {
            return Decision::Reject(FailureCode::OperationReplayExpired);
        }
        ExistingOperation::Replay(receipt) => return Decision::Replay(receipt),
    }
    let current_generation = current.map_or(0, |record| record.generation);
    if let Some(expected) = context.expected_generation
        && expected != current_generation
    {
        return Decision::Reject(FailureCode::StaleGeneration);
    }
    if current_generation == u64::MAX {
        return Decision::Reject(FailureCode::GenerationExhausted);
    }

    match command {
        Command::Create(create) => reduce_create(current, create, context, target_id, &operation_id, &fingerprints),
        Command::Message(MessageCommand::Send { id, content }) => {
            reduce_send(current, id, content, context, &operation_id, &fingerprints)
        }
        Command::Message(MessageCommand::Milestone { .. }) => {
            Decision::Reject(FailureCode::MilestoneRequiresActiveWork)
        }
        Command::Relationship(relationship) => {
            reduce_relationship(current, relationship, context, &operation_id, &fingerprints, bootstrap)
        }
        Command::Configure(configure) => reduce_configure(current, configure, context, &operation_id, &fingerprints),
        Command::Lifecycle(lifecycle) => reduce_lifecycle(current, lifecycle, context, &operation_id, &fingerprints),
        Command::Inspect(_) => Decision::Reject(FailureCode::StoreFailure),
    }
}

/// Works out what a milestone report should do to the reporter's own record.
fn reduce_milestone(
    current: &Record,
    ledger: &Ledger,
    command: &Command,
    name: &SubagentName,
    context: &Context,
    operation_id: &OperationId,
) -> Decision {
    let Some(parent_id) = current
        .parent_id
        .as_ref()
        .filter(|_| current.child_id == context.actor_id)
    else {
        return Decision::Reject(FailureCode::InvalidMilestoneCaller);
    };
    let fingerprints = match resolved_operation_fingerprints(command, context, &current.child_id, None) {
        Ok(fingerprints) => fingerprints,
        Err(code) => return Decision::Reject(code),
    };
    let Some(identity) = trusted_operation_identity(operation_id, context) else {
        return Decision::Reject(FailureCode::InvalidOperationId);
    };
    match existing_operation(Some(current), operation_id, fingerprints.request, None, identity) {
        ExistingOperation::Absent => {}
        ExistingOperation::Conflict => return Decision::Reject(FailureCode::OperationConflict),
        ExistingOperation::Expired => {
            return Decision::Reject(FailureCode::OperationReplayExpired);
        }
        ExistingOperation::Replay(receipt) => return Decision::Replay(receipt),
    }
    if let Some(expected) = context.expected_generation
        && expected != current.generation
    {
        return Decision::Reject(FailureCode::StaleGeneration);
    }
    let Some(work) = current
        .queue
        .iter()
        .find(|message| message.status == QueueStatus::Running)
    else {
        return Decision::Reject(FailureCode::NoActiveWork);
    };
    let Some(notification) = ledger
        .work_notifications()
        .iter()
        .find(|candidate| candidate.work_id == work.id)
    else {
        return Decision::Reject(FailureCode::UndeclaredMilestone);
    };
    if !notification.declares(name) {
        return Decision::Reject(FailureCode::UndeclaredMilestone);
    }
    if let Some(existing) = find_milestone_event(&current.events, name, Some(&work.id)) {
        for receipt in &current.operations {
            let Some(event) = event_for_sequence(current, receipt.event_sequence) else {
                continue;
            };
            if !matches!(event.kind, EventKind::MilestoneEmitted { .. }) {
                continue;
            }
            if event.id == *existing.operation_id {
                return Decision::Replay(receipt.clone());
            }
        }
        return Decision::Reject(FailureCode::InvalidState);
    }
    let parent_id = parent_id.clone();
    finish_mutation(
        current.clone(),
        operation_id,
        &fingerprints,
        OutcomeCode::MilestoneEmitted,
        EventKind::MilestoneEmitted {
            operation_id: operation_id.clone(),
            source_child_id: current.child_id.clone(),
            target_parent_id: parent_id,
            work_item_id: work.id.clone(),
            name: name.clone(),
        },
        context.timestamp_ms,
    )
}

/// The first milestone event under that name, and that work item where one is
/// named.
fn find_milestone_event<'record>(
    events: &'record [Event],
    name: &SubagentName,
    work_id: Option<&OperationId>,
) -> Option<MilestoneView<'record>> {
    events.iter().find_map(|event| {
        let EventKind::MilestoneEmitted {
            operation_id,
            source_child_id,
            target_parent_id,
            work_item_id,
            name: emitted,
        } = &event.kind
        else {
            return None;
        };
        if emitted != name || work_id.is_some_and(|id| work_item_id != id) {
            return None;
        }
        Some(MilestoneView {
            operation_id,
            source_child_id,
            target_parent_id,
            work_item_id,
            name: emitted,
            timestamp_ms: event.timestamp_ms,
        })
    })
}

/// The milestone the receipt was written for, when it wrote one.
fn milestone_event_for_receipt<'record>(
    record: &'record Record,
    receipt: &OperationReceipt,
) -> Option<MilestoneView<'record>> {
    let event = event_for_sequence(record, receipt.event_sequence)?;
    let EventKind::MilestoneEmitted {
        operation_id,
        source_child_id,
        target_parent_id,
        work_item_id,
        name,
    } = &event.kind
    else {
        return None;
    };
    Some(MilestoneView {
        operation_id,
        source_child_id,
        target_parent_id,
        work_item_id,
        name,
        timestamp_ms: event.timestamp_ms,
    })
}

/// The event at that sequence, when the record still holds it.
fn event_for_sequence(record: &Record, sequence: u64) -> Option<&Event> {
    if sequence <= record.events_evicted_through || sequence >= record.next_event_sequence {
        return None;
    }
    let index = sequence - record.events_evicted_through - 1;
    record.events.get(usize::try_from(index).ok()?)
}

/// The issuance domain this call may be replayed within, if the id and the
/// context agree on one.
fn trusted_operation_identity(operation_id: &OperationId, context: &Context) -> Option<TrustedOperationIdentity> {
    let parsed = BoundOperationIdentity::of(operation_id);
    let Some(admitted) = context.operation_identity else {
        return parsed.is_none().then_some(TrustedOperationIdentity::Legacy);
    };
    let bound = parsed?;
    if bound.source != admitted.identity.source || bound.epoch != admitted.identity.epoch {
        return None;
    }
    Some(TrustedOperationIdentity::Bound {
        identity: bound,
        admitted: admitted.admitted,
    })
}

/// What the record already says about this operation.
fn existing_operation(
    current: Option<&Record>,
    operation_id: &OperationId,
    request_fingerprint: RequestFingerprint,
    legacy_request_fingerprint: Option<RequestFingerprint>,
    identity: TrustedOperationIdentity,
) -> ExistingOperation {
    let Some(record) = current else {
        return match identity {
            TrustedOperationIdentity::Legacy => ExistingOperation::Absent,
            TrustedOperationIdentity::Bound { identity, admitted } => match identity.authority {
                OperationIdentityAuthority::ProcessLocal => ExistingOperation::Expired,
                OperationIdentityAuthority::Manager if admitted => ExistingOperation::Absent,
                OperationIdentityAuthority::Manager => ExistingOperation::Expired,
            },
        };
    };
    for operation in &record.operations {
        if operation.id != *operation_id || !receipt_identity_matches(operation, identity) {
            continue;
        }
        if operation.request_fingerprint != request_fingerprint
            && legacy_request_fingerprint != Some(operation.request_fingerprint)
        {
            return ExistingOperation::Conflict;
        }
        return ExistingOperation::Replay(operation.clone());
    }
    match identity {
        TrustedOperationIdentity::Legacy if record.legacy_replay_closed => ExistingOperation::Expired,
        TrustedOperationIdentity::Legacy => ExistingOperation::Absent,
        TrustedOperationIdentity::Bound { identity, admitted } => match identity.authority {
            OperationIdentityAuthority::ProcessLocal => ExistingOperation::Expired,
            OperationIdentityAuthority::Manager => {
                let floor = match identity.source {
                    OperationIdentitySource::Model => record.model_replay_floor,
                    OperationIdentitySource::Human => record.human_replay_floor,
                };
                if identity.epoch < floor || !admitted {
                    ExistingOperation::Expired
                } else {
                    ExistingOperation::Absent
                }
            }
        },
    }
}

/// Whether a stored receipt belongs to the domain this call was made in.
fn receipt_identity_matches(receipt: &OperationReceipt, identity: TrustedOperationIdentity) -> bool {
    match identity {
        TrustedOperationIdentity::Legacy => receipt.identity.is_none(),
        TrustedOperationIdentity::Bound { identity, .. } => {
            receipt.identity
                == Some(ReceiptIdentity {
                    source: identity.source,
                    epoch: identity.epoch,
                })
        }
    }
}

/// The three digests this command is recognized by.
fn resolved_operation_fingerprints(
    command: &Command,
    context: &Context,
    target_id: &SessionId,
    bootstrap: Option<&Configuration>,
) -> Result<OperationFingerprints, FailureCode> {
    let source_id = match command {
        Command::Create(create) => create.prompt.as_ref().map(|_| context.actor_id.as_str()),
        Command::Message(_) => Some(context.actor_id.as_str()),
        Command::Inspect(_) | Command::Relationship(_) | Command::Configure(_) | Command::Lifecycle(_) => None,
    };
    let effective_parent_id = match command {
        Command::Create(_) => Some(context.actor_id.as_str()),
        Command::Relationship(relationship) => match relationship.action {
            RelationshipAction::Attach => Some(
                relationship
                    .parent_id
                    .as_ref()
                    .map_or_else(|| context.actor_id.as_str(), SessionId::as_str),
            ),
            RelationshipAction::Detach => None,
            RelationshipAction::Reparent => Some(
                relationship
                    .parent_id
                    .as_ref()
                    .ok_or(FailureCode::RelationshipMissingParent)?
                    .as_str(),
            ),
        },
        Command::Inspect(_) | Command::Message(_) | Command::Configure(_) | Command::Lifecycle(_) => None,
    };
    let request = OperationRequestFingerprintInput {
        command,
        actor_id: context.actor_id.as_str(),
        target_id: target_id.as_str(),
        source_id,
        effective_parent_id,
    };
    let request_fingerprint = RequestFingerprint::of(&request);
    let bootstrap_configuration = match command {
        Command::Relationship(relationship) if relationship.action == RelationshipAction::Attach => bootstrap,
        _ => None,
    };
    Ok(OperationFingerprints {
        request: match command {
            Command::Relationship(_) => {
                relationship_request_fingerprint(request_fingerprint, &context.relationship_authorization)
            }
            _ => request_fingerprint,
        },
        legacy_request: RequestFingerprint::legacy_implicit_auto_create(&request),
        effect: OperationFingerprint::of(&OperationFingerprintInput {
            request,
            bootstrap_configuration,
        }),
    })
}

/// The digest a relationship request is recognized by, authority included.
///
/// Two callers asking for the same move under different authority are asking
/// for different things: one of them may proceed and the other may not, so a
/// receipt written for one must not answer the other.
fn relationship_request_fingerprint(
    command_fingerprint: RequestFingerprint,
    authorization: &RelationshipAuthorization,
) -> RequestFingerprint {
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.subagent.relationship-request.v1\0");
    hasher.update(command_fingerprint.as_hash().as_bytes());
    match authorization {
        RelationshipAuthorization::None => hasher.update(b"none\0"),
        RelationshipAuthorization::Direct => hasher.update(b"direct\0"),
        RelationshipAuthorization::Approval(approval_id) => {
            hasher.update(b"approval\0");
            hasher.update(approval_id.as_str().as_bytes());
            hasher.update(b"\0");
        }
    }
    RequestFingerprint::from_digest(hasher.finish())
}

/// Works out what starting a child should write.
fn reduce_create(
    current: Option<&Record>,
    command: &CreateCommand,
    context: &Context,
    target_id: &SessionId,
    operation_id: &OperationId,
    fingerprints: &OperationFingerprints,
) -> Decision {
    if current.is_some() {
        return Decision::Reject(FailureCode::InvalidState);
    }
    finish_mutation(
        build_create_record(command, context, target_id, operation_id),
        operation_id,
        fingerprints,
        OutcomeCode::Created,
        EventKind::Created,
        context.timestamp_ms,
    )
}

/// The record a child starts life as.
fn build_create_record(
    command: &CreateCommand,
    context: &Context,
    target_id: &SessionId,
    operation_id: &OperationId,
) -> Record {
    let queue = command.prompt.as_ref().map_or_else(Vec::new, |prompt| {
        vec![make_queued_message(operation_id, &context.actor_id, prompt, context)]
    });
    Record {
        child_id: target_id.clone(),
        generation: 0,
        parent_id: Some(context.actor_id.clone()),
        mode: command.mode,
        configuration: command.configuration.clone(),
        state: if command.prompt.is_some() {
            State::Queued
        } else {
            State::Idle
        },
        archived_from: None,
        queue,
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: context.timestamp_ms,
        updated_at_ms: context.timestamp_ms,
        worktree: context.created_child_worktree.clone(),
    }
}

/// Works out what queuing a turn should write.
fn reduce_send(
    current: Option<&Record>,
    target_id: &SessionId,
    content: &str,
    context: &Context,
    operation_id: &OperationId,
    fingerprints: &OperationFingerprints,
) -> Decision {
    let Some(source) = current else {
        return Decision::Reject(FailureCode::ControlNotFound);
    };
    if source.child_id != *target_id {
        return Decision::Reject(FailureCode::StoreFailure);
    }
    let direct_parent = source.parent_id.as_ref() == Some(&context.actor_id);
    let authorized_root = match &context.target_authorization {
        TargetAuthorization::None => false,
        TargetAuthorization::AttachedToRoot(root_id) => *root_id == context.actor_id,
    };
    if !direct_parent && !authorized_root {
        return Decision::Reject(FailureCode::InvalidState);
    }
    if source.mode == Mode::OneOff {
        return Decision::Reject(FailureCode::OneOffNotMessageable);
    }
    if matches!(
        source.state,
        State::Archived | State::Completed | State::Failed | State::Cancelled
    ) {
        return Decision::Reject(FailureCode::InvalidState);
    }
    let mut next = source.clone();
    next.queue
        .push(make_queued_message(operation_id, &context.actor_id, content, context));
    if next.state == State::Idle {
        next.state = State::Queued;
    }
    finish_mutation(
        next,
        operation_id,
        fingerprints,
        OutcomeCode::MessageQueued,
        EventKind::MessageQueued {
            message_id: operation_id.clone(),
        },
        context.timestamp_ms,
    )
}

/// Works out what moving a child should write.
fn reduce_relationship(
    current: Option<&Record>,
    command: &RelationshipCommand,
    context: &Context,
    operation_id: &OperationId,
    fingerprints: &OperationFingerprints,
    bootstrap: Option<&Configuration>,
) -> Decision {
    if matches!(
        command.action,
        RelationshipAction::Attach | RelationshipAction::Reparent
    ) && context.relationship_authorization == RelationshipAuthorization::None
    {
        return Decision::Reject(FailureCode::RelationshipAuthorizationRequired);
    }
    let mut next = match current {
        Some(record) => record.clone(),
        None => {
            let Some(configuration) = bootstrap else {
                return Decision::Reject(FailureCode::ControlNotFound);
            };
            detached_record(&command.id, configuration, context.timestamp_ms)
        }
    };
    if next
        .queue
        .iter()
        .any(|work| matches!(work.status, QueueStatus::Running | QueueStatus::AwaitingApproval))
    {
        return Decision::Reject(FailureCode::InvalidState);
    }
    let previous_parent = next.parent_id.clone();
    let proposed_parent = match command.action {
        RelationshipAction::Attach => Some(command.parent_id.clone().unwrap_or_else(|| context.actor_id.clone())),
        RelationshipAction::Detach => None,
        RelationshipAction::Reparent => {
            let Some(parent_id) = command.parent_id.clone() else {
                return Decision::Reject(FailureCode::RelationshipMissingParent);
            };
            Some(parent_id)
        }
    };
    match command.action {
        RelationshipAction::Attach if next.parent_id.is_some() => {
            return Decision::Reject(FailureCode::RelationshipAlreadyParented);
        }
        RelationshipAction::Detach | RelationshipAction::Reparent if next.parent_id.is_none() => {
            return Decision::Reject(FailureCode::RelationshipMissingParent);
        }
        _ => {}
    }
    next.parent_id = proposed_parent.clone();
    finish_mutation(
        next,
        operation_id,
        fingerprints,
        OutcomeCode::RelationshipChanged,
        EventKind::RelationshipChanged {
            previous_parent_id: previous_parent,
            parent_id: proposed_parent,
        },
        context.timestamp_ms,
    )
}

/// Works out what reconfiguring a child should write.
fn reduce_configure(
    current: Option<&Record>,
    command: &ConfigureCommand,
    context: &Context,
    operation_id: &OperationId,
    fingerprints: &OperationFingerprints,
) -> Decision {
    let Some(source) = current else {
        return Decision::Reject(FailureCode::ControlNotFound);
    };
    if source.state != State::Idle {
        return Decision::Reject(FailureCode::InvalidState);
    }
    let mut next = source.clone();
    if let Some(name) = &command.name {
        next.configuration.name = name.clone();
    }
    if let Some(model) = &command.model {
        next.configuration.model = Some(model.clone());
    }
    if let Some(effort) = &command.effort {
        next.configuration.effort = Some(effort.clone());
    }
    if let Some(permission_mode) = command.permission_mode {
        next.configuration.permission_mode = permission_mode;
    }
    if let Some(notifications) = &command.notifications {
        next.configuration.notifications = notifications.clone();
    }
    finish_mutation(
        next,
        operation_id,
        fingerprints,
        OutcomeCode::Configured,
        EventKind::Configured,
        context.timestamp_ms,
    )
}

/// Works out what a lifecycle command should write.
fn reduce_lifecycle(
    current: Option<&Record>,
    command: &LifecycleCommand,
    context: &Context,
    operation_id: &OperationId,
    fingerprints: &OperationFingerprints,
) -> Decision {
    let Some(source) = current else {
        return Decision::Reject(FailureCode::ControlNotFound);
    };
    let mut next = source.clone();
    let previous = next.state;
    let has_pending = if command.action == LifecycleAction::Resume {
        has_resumable_messages(&next.queue)
    } else {
        has_pending_messages(&next.queue)
    };
    let Ok(next_state) = next_lifecycle_state(next.mode, next.state, command.action, has_pending, next.archived_from)
    else {
        return Decision::Reject(FailureCode::InvalidState);
    };
    if matches!(command.action, LifecycleAction::Cancel | LifecycleAction::Close) {
        cancel_pending_messages(&mut next.queue);
    }
    if command.action == LifecycleAction::Close {
        next.archived_from = Some(match previous {
            State::Queued | State::Running | State::AwaitingApproval => {
                if next.mode == Mode::Persistent {
                    State::Idle
                } else {
                    State::Cancelled
                }
            }
            other => other,
        });
    }
    if command.action == LifecycleAction::Reopen {
        next.archived_from = None;
    }
    next.state = next_state;
    finish_mutation(
        next,
        operation_id,
        fingerprints,
        OutcomeCode::LifecycleChanged,
        EventKind::LifecycleChanged {
            previous,
            current: next_state,
        },
        context.timestamp_ms,
    )
}

/// Turns a record somebody has finished editing into a decision to commit it.
///
/// Everything a mutation writes lands under one revision: the event that says
/// what was asked for, every work transition the change implies, and the
/// receipt. A reader that sees any of them sees all of them, which is what
/// makes a revision a step rather than a sequence of steps.
fn finish_mutation(
    mut next: Record,
    operation_id: &OperationId,
    fingerprints: &OperationFingerprints,
    code: OutcomeCode,
    event_kind: EventKind,
    timestamp_ms: UnixMillis,
) -> Decision {
    let sequence = next.next_event_sequence;
    let Some(revision) = next.generation.checked_add(1) else {
        return Decision::Reject(FailureCode::GenerationExhausted);
    };
    next.events.push(Event {
        sequence,
        revision,
        id: operation_id.clone(),
        timestamp_ms,
        kind: event_kind,
    });
    let Some(after_event) = next.next_event_sequence.checked_add(1) else {
        return Decision::Reject(FailureCode::GenerationExhausted);
    };
    next.next_event_sequence = after_event;

    if matches!(code, OutcomeCode::Created | OutcomeCode::MessageQueued)
        && let Some(work_item_id) = find_queued_message(&next.queue, operation_id).map(|message| message.id.clone())
    {
        let transition = TransitionInput {
            work_item_id,
            previous: None,
            current: QueueStatus::Pending,
            reason: None,
        };
        if append_at_revision(&mut next, revision, &transition, timestamp_ms).is_err() {
            return Decision::Reject(FailureCode::GenerationExhausted);
        }
    }

    let transitions: Vec<TransitionInput> = next
        .queue
        .iter()
        .filter_map(|message| {
            let previous = last_work_status(&next.events, &message.id);
            (previous != Some(message.status)).then(|| TransitionInput {
                work_item_id: message.id.clone(),
                previous,
                current: message.status,
                reason: message.cancellation_reason.clone(),
            })
        })
        .collect();
    for transition in &transitions {
        if append_at_revision(&mut next, revision, transition, timestamp_ms).is_err() {
            return Decision::Reject(FailureCode::GenerationExhausted);
        }
    }
    next.generation = revision;
    next.updated_at_ms = timestamp_ms;

    let receipt = make_receipt(
        operation_id,
        fingerprints,
        code,
        &next.child_id.clone(),
        next.generation,
        sequence,
    );
    next.operations.push(receipt.clone());
    note_accepted_identity(&mut next, &receipt);
    Decision::Commit {
        record: Box::new(next),
        receipt,
    }
}

/// Records that this child has now taken an operation from an issuance domain.
///
/// Taking one closes replay for ids from before domains existed, because an id
/// that belongs to no domain can no longer be told apart from one that belongs
/// to a domain this child has moved past.
fn note_accepted_identity(record: &mut Record, receipt: &OperationReceipt) {
    let Some(identity) = receipt.identity else {
        return;
    };
    record.legacy_replay_closed = true;
    let Some(bound) = BoundOperationIdentity::of(&receipt.id) else {
        return;
    };
    if bound.authority != OperationIdentityAuthority::Manager {
        return;
    }
    match identity.source {
        OperationIdentitySource::Model => {
            record.model_epoch_high = record.model_epoch_high.max(identity.epoch);
        }
        OperationIdentitySource::Human => {
            record.human_epoch_high = record.human_epoch_high.max(identity.epoch);
        }
    }
}

/// The queued turn under that id.
fn find_queued_message<'queue>(queue: &'queue [QueuedMessage], id: &OperationId) -> Option<&'queue QueuedMessage> {
    queue.iter().find(|message| message.id == *id)
}

/// The delivery the record placed at that sequence.
fn find_delivery_by_sequence(deliveries: &[Delivery], sequence: u64) -> Option<&Delivery> {
    deliveries.iter().find(|delivery| delivery.sequence == sequence)
}

/// Where that piece of work was last recorded as being.
fn last_work_status(events: &[Event], work_item_id: &OperationId) -> Option<QueueStatus> {
    events.iter().rev().find_map(|event| match &event.kind {
        EventKind::WorkTransition {
            work_item_id: id,
            current,
            ..
        } if id == work_item_id => Some(*current),
        _ => None,
    })
}

/// The receipt one operation is answered with.
fn make_receipt(
    operation_id: &OperationId,
    fingerprints: &OperationFingerprints,
    code: OutcomeCode,
    target_id: &SessionId,
    generation: u64,
    event_sequence: u64,
) -> OperationReceipt {
    OperationReceipt {
        id: operation_id.clone(),
        request_fingerprint: fingerprints.request,
        fingerprint: fingerprints.effect,
        code,
        target_id: target_id.clone(),
        generation,
        event_sequence,
        identity: BoundOperationIdentity::of(operation_id).map(|bound| ReceiptIdentity {
            source: bound.source,
            epoch: bound.epoch,
        }),
    }
}

/// The record a child that is being attached from nothing starts out as.
fn detached_record(child_id: &SessionId, configuration: &Configuration, timestamp_ms: UnixMillis) -> Record {
    Record {
        child_id: child_id.clone(),
        generation: 0,
        parent_id: None,
        mode: Mode::Persistent,
        configuration: configuration.clone(),
        state: State::Idle,
        archived_from: None,
        queue: Vec::new(),
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: timestamp_ms,
        updated_at_ms: timestamp_ms,
        worktree: None,
    }
}

/// One turn, queued, carrying whatever evidence the caller was given.
fn make_queued_message(
    operation_id: &OperationId,
    source_id: &SessionId,
    content: &str,
    context: &Context,
) -> QueuedMessage {
    QueuedMessage {
        root_user_intent_context: context.root_user_intent_context.clone(),
        root_user_evidence: context.root_user_evidence.clone(),
        ..QueuedMessage::new(operation_id.clone(), source_id.clone(), content, context.timestamp_ms)
    }
}

/// Stops every turn a lifecycle command is allowed to stop.
fn cancel_pending_messages(queue: &mut [QueuedMessage]) {
    let reason = const { CancellationReason::from_static(LIFECYCLE_CANCELLATION_REASON) };
    for message in queue {
        if !matches!(
            message.status,
            QueueStatus::Pending | QueueStatus::Running | QueueStatus::AwaitingApproval | QueueStatus::Interrupted
        ) {
            continue;
        }
        message.cancellation_reason = Some(reason.clone());
        message.status = QueueStatus::Cancelled;
    }
}

/// Whether anything is waiting to be picked up.
fn has_pending_messages(queue: &[QueuedMessage]) -> bool {
    queue.iter().any(|message| message.status == QueueStatus::Pending)
}

/// Whether anything would be picked up again by a resume.
fn has_resumable_messages(queue: &[QueuedMessage]) -> bool {
    queue
        .iter()
        .any(|message| matches!(message.status, QueueStatus::Pending | QueueStatus::Interrupted))
}

#[cfg(test)]
mod tests;
