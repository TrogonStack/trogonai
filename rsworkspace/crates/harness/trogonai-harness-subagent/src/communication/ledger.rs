//! The record itself, and everything that may be asked of one.

use std::num::NonZeroU64;

use trogonai_harness_permissions::SessionGrants;
use trogonai_harness_types::{SessionId, UnixMillis};

use crate::name::OperationId;
use crate::notification::NotificationPolicy;
use crate::operation::{BoundOperationIdentity, OperationIdentityAuthority};
use crate::queue::QueuedMessage;
use crate::validation::within_bounded_text;

use super::approval::{
    AdmissionGrants, Approval, ApprovalDecision, ApprovalInput, Invalidation, RegisterApproval, ResolvedStatus,
};
use super::budget::delivery_admission_fits;
use super::cursor::{ConsumerCursor, PartialMessage, Projection, RetentionTarget};
use super::delivery::{AppendResult, Delivery, DeliveryInput, DeliveryKind, DeliveryPayload, Page, PageLimit};
use super::parent::{
    ParentAcknowledgement, ParentDeliveryPart, ParentDeliveryPayload, ParentPage, own_parent_delivery_part,
    own_parent_retention_gap, select_message_part_end,
};
use super::replay::OperationReplay;
use super::text::ConsumerId;
use super::work::WorkNotification;
use super::{
    CAPACITY_CONTRACT_VERSION, MAX_APPROVAL_PROJECTION_BYTES, MAX_APPROVALS, MAX_AUTHORITY_GRANTS, MAX_CONSUMERS,
    MAX_DELIVERIES, MAX_DELIVERY_CONTENT_BYTES, MAX_RETENTION_TARGETS,
};

/// Why a change to a communication record was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum MutationError {
    /// The delivery was not one this record will hold.
    #[error("that is not a delivery this record will hold")]
    InvalidDelivery,
    /// The record has been revised as many times as a number can count.
    #[error("this record has been revised as many times as it can be")]
    GenerationExhausted,
    /// The record has numbered as many deliveries as a number can count.
    #[error("this record has numbered as many deliveries as it can")]
    SequenceExhausted,
    /// No more readers may hold a cursor into this record.
    #[error("no more readers may hold a cursor into this record")]
    TooManyConsumers,
    /// No more targets may carry evidence that something was thrown away.
    #[error("no more targets may carry eviction evidence")]
    TooManyRetentionTargets,
    /// The cursor did not come from this record.
    #[error("that cursor did not come from this record")]
    InvalidCursor,
    /// What the cursor was pointing at has been thrown away.
    #[error("what that cursor was pointing at is gone")]
    StaleCursor,
    /// The reporting policy was not one this record will hold.
    #[error("that is not a reporting policy this record will hold")]
    InvalidNotification,
    /// The milestone reported was never one the child was asked to report.
    #[error("that milestone was never asked for")]
    UndeclaredMilestone,
    /// The milestone was already reported.
    #[error("that milestone was already reported")]
    DuplicateMilestone,
    /// The approval was not one this record will hold.
    #[error("that is not an approval this record will hold")]
    InvalidApproval,
    /// That approval id already stands for something else.
    #[error("that approval id already stands for something else")]
    ApprovalConflict,
    /// The record has granted as much authority as a number can count.
    #[error("this record has granted as much authority as it can")]
    AuthorityExhausted,
    /// The record has no room left for that.
    #[error("this record has no room left for that")]
    CapacityExceeded,
    /// The operation is older than the replay this record still admits.
    #[error("that operation is too old to be replayed")]
    ReplayExpired,
}

/// A record this boundary would not have written.
///
/// Renamed here because the crate already has a [`crate::validation::ValidationError`] about
/// what may be asked of a child, and one of the two names had to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("that is not a record this boundary would have written")]
pub struct InvalidLedgerError;

/// The former name of [`InvalidLedgerError`].
pub type InvalidLedger = InvalidLedgerError;

/// One child's durable communication record.
///
/// Every method here is a reduction over what is already written down: nothing
/// reads a clock, writes a file, or wakes anybody. The owner that called one
/// commits the result and then does those things.
///
/// That is the store's problem rather than this one's, so the list is always a list here and
/// the store supplies an empty one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ledger {
    session_id: SessionId,
    capacity_version: u64,
    generation: u64,
    next_sequence: NonZeroU64,
    deliveries: Vec<Delivery>,
    cursors: Vec<ConsumerCursor>,
    retention_targets: Vec<RetentionTarget>,
    work_notifications: Vec<WorkNotification>,
    approvals: Vec<Approval>,
    parent_turn_evicted_through: u64,
    authority_generation: u64,
    authority_grants: SessionGrants,
    replay: OperationReplay,
}

impl Ledger {
    /// The empty record one child starts with.
    #[must_use]
    pub fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            capacity_version: CAPACITY_CONTRACT_VERSION,
            generation: 0,
            next_sequence: NonZeroU64::MIN,
            deliveries: Vec::new(),
            cursors: Vec::new(),
            retention_targets: Vec::new(),
            work_notifications: Vec::new(),
            approvals: Vec::new(),
            parent_turn_evicted_through: 0,
            authority_generation: 0,
            authority_grants: SessionGrants::new(),
            replay: OperationReplay::default(),
        }
    }

    /// Whose record this is.
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Which capacity contract this record was written under.
    #[must_use]
    pub const fn capacity_version(&self) -> u64 {
        self.capacity_version
    }

    /// How many times this record has been revised.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The number the next delivery will be given.
    #[must_use]
    pub const fn next_sequence(&self) -> NonZeroU64 {
        self.next_sequence
    }

    /// Everything the record still holds, oldest first.
    #[must_use]
    pub fn deliveries(&self) -> &[Delivery] {
        &self.deliveries
    }

    /// Where each reader has got to.
    #[must_use]
    pub fn cursors(&self) -> &[ConsumerCursor] {
        &self.cursors
    }

    /// What each route has lost to eviction.
    #[must_use]
    pub fn retention_targets(&self) -> &[RetentionTarget] {
        &self.retention_targets
    }

    /// The reporting timers running under this child's work.
    #[must_use]
    pub fn work_notifications(&self) -> &[WorkNotification] {
        &self.work_notifications
    }

    /// The approvals this record holds.
    #[must_use]
    pub fn approvals(&self) -> &[Approval] {
        &self.approvals
    }

    /// How many times standing authority has been added to.
    #[must_use]
    pub const fn authority_generation(&self) -> u64 {
        self.authority_generation
    }

    /// The standing grants the tree root holds.
    #[must_use]
    pub const fn authority_grants(&self) -> &SessionGrants {
        &self.authority_grants
    }

    /// What this record will still admit under an operation id.
    #[must_use]
    pub const fn replay(&self) -> OperationReplay {
        self.replay
    }

    /// Nothing writes it: route-scoped [`ConsumerCursor::stale`] is what says
    /// what a reader lost. It is carried so that a record written by the
    /// reference reads back and writes out unchanged.
    #[must_use]
    pub const fn parent_turn_evicted_through(&self) -> u64 {
        self.parent_turn_evicted_through
    }

    /// Whether this is a record this boundary would have written.
    ///
    /// All of those are what the types here mean, so none of them can be false.
    ///
    /// # Errors
    ///
    /// [`InvalidLedgerError`] on the first rule that does not hold.
    pub fn validate(&self) -> Result<(), InvalidLedgerError> {
        if self.capacity_version > CAPACITY_CONTRACT_VERSION
            || self.deliveries.len() > MAX_DELIVERIES
            || self.cursors.len() > MAX_CONSUMERS
            || self.retention_targets.len() > MAX_RETENTION_TARGETS
            || self.approvals.len() > MAX_APPROVALS
            || self.parent_turn_evicted_through >= self.next_sequence.get()
        {
            return Err(InvalidLedgerError);
        }
        self.validate_deliveries()?;
        self.validate_cursors()?;
        self.validate_retention_targets()?;
        self.validate_work_notifications()?;
        self.validate_approvals()?;
        self.validate_authority()?;
        if self.capacity_version == CAPACITY_CONTRACT_VERSION && !self.capacity_contract_satisfied() {
            return Err(InvalidLedgerError);
        }
        Ok(())
    }

    fn validate_deliveries(&self) -> Result<(), InvalidLedgerError> {
        let mut has_bound_operation = false;
        let mut prior_sequence = 0;
        let mut prior_revision = 0;
        for (index, delivery) in self.deliveries.iter().enumerate() {
            if delivery.sequence == 0
                || delivery.revision == 0
                || delivery.revision > self.generation
                || delivery.revision <= prior_revision
                || (index != 0 && delivery.sequence != prior_sequence + 1)
                || delivery.sequence >= self.next_sequence.get()
            {
                return Err(InvalidLedgerError);
            }
            if self.capacity_version == CAPACITY_CONTRACT_VERSION && !delivery_admission_fits(delivery) {
                return Err(InvalidLedgerError);
            }
            if self.deliveries[..index].iter().any(|prior| prior.id == delivery.id) {
                return Err(InvalidLedgerError);
            }
            if let Some(bound) = delivery.operation_id.as_ref().and_then(BoundOperationIdentity::of) {
                has_bound_operation = true;
                if bound.authority == OperationIdentityAuthority::Manager
                    && !self.replay.window(bound.source).reaches(bound.epoch)
                {
                    return Err(InvalidLedgerError);
                }
            }
            prior_sequence = delivery.sequence;
            prior_revision = delivery.revision;
        }
        if has_bound_operation && !self.replay.is_closed() {
            return Err(InvalidLedgerError);
        }
        if !self.deliveries.is_empty() && prior_sequence + 1 != self.next_sequence.get() {
            return Err(InvalidLedgerError);
        }
        Ok(())
    }

    fn validate_cursors(&self) -> Result<(), InvalidLedgerError> {
        for (index, cursor) in self.cursors.iter().enumerate() {
            if cursor.acknowledged_sequence >= self.next_sequence.get() {
                return Err(InvalidLedgerError);
            }
            if cursor.partial.is_some()
                && (cursor.projection == Projection::Human || !valid_partial_message_cursor(&self.deliveries, cursor))
            {
                return Err(InvalidLedgerError);
            }
            let retained = self
                .deliveries
                .first()
                .is_none_or(|oldest| cursor.acknowledged_sequence >= oldest.sequence);
            if cursor.acknowledged_sequence != 0
                && retained
                && !delivery_sequence_targets(
                    &self.deliveries,
                    cursor.acknowledged_sequence,
                    &cursor.target_id,
                    cursor.projection,
                )
            {
                return Err(InvalidLedgerError);
            }
            if self.cursors[..index].iter().any(|prior| {
                prior.consumer_id == cursor.consumer_id
                    && prior.target_id == cursor.target_id
                    && prior.projection == cursor.projection
            }) {
                return Err(InvalidLedgerError);
            }
        }
        Ok(())
    }

    fn validate_retention_targets(&self) -> Result<(), InvalidLedgerError> {
        for (index, target) in self.retention_targets.iter().enumerate() {
            if (target.human_evicted_through == 0 && target.parent_turn_evicted_through == 0)
                || target.human_evicted_through >= self.next_sequence.get()
                || target.parent_turn_evicted_through >= self.next_sequence.get()
            {
                return Err(InvalidLedgerError);
            }
            if self.retention_targets[..index]
                .iter()
                .any(|prior| prior.target_id == target.target_id)
            {
                return Err(InvalidLedgerError);
            }
        }
        Ok(())
    }

    fn validate_work_notifications(&self) -> Result<(), InvalidLedgerError> {
        for (index, work) in self.work_notifications.iter().enumerate() {
            if !work.policy.admissible() {
                return Err(InvalidLedgerError);
            }
            if work.policy.report_interval_ms.is_some() && work.stopped != work.next_due_ms.is_none() {
                return Err(InvalidLedgerError);
            }
            if self.work_notifications[..index]
                .iter()
                .any(|prior| prior.work_id == work.work_id)
            {
                return Err(InvalidLedgerError);
            }
        }
        Ok(())
    }

    fn validate_approvals(&self) -> Result<(), InvalidLedgerError> {
        for (index, approval) in self.approvals.iter().enumerate() {
            if !approval.projection_fits() {
                return Err(InvalidLedgerError);
            }
            if approval
                .resolution
                .revision()
                .is_some_and(|revision| revision.get() > self.generation)
            {
                return Err(InvalidLedgerError);
            }
            if approval.identity_fingerprint != approval.recomputed_identity_fingerprint() {
                return Err(InvalidLedgerError);
            }
            if self.approvals[..index].iter().any(|prior| prior.id == approval.id) {
                return Err(InvalidLedgerError);
            }
        }
        Ok(())
    }

    fn validate_authority(&self) -> Result<(), InvalidLedgerError> {
        let grants = self.authority_grants.grants();
        if grants.len() > MAX_AUTHORITY_GRANTS {
            return Err(InvalidLedgerError);
        }
        for (index, grant) in grants.iter().enumerate() {
            if !within_bounded_text(grant.permission.as_str(), MAX_DELIVERY_CONTENT_BYTES)
                || !within_bounded_text(grant.pattern.as_str(), MAX_APPROVAL_PROJECTION_BYTES)
            {
                return Err(InvalidLedgerError);
            }
            if grants[..index].contains(grant) {
                return Err(InvalidLedgerError);
            }
        }
        Ok(())
    }

    /// Puts one delivery in.
    ///
    /// Repeating a delivery that is already in is not an error: the same id
    /// carrying the same thing answers with the sequence it already has.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidDelivery`] when that id already stands for
    /// something else, [`MutationError::ReplayExpired`] when the operation it
    /// belongs to is older than what this record still admits,
    /// [`MutationError::CapacityExceeded`] when it is too large to retain, and
    /// [`MutationError::SequenceExhausted`] or
    /// [`MutationError::GenerationExhausted`] when a number has run out.
    pub fn append_delivery(&mut self, input: DeliveryInput) -> Result<AppendResult, MutationError> {
        for delivery in &self.deliveries {
            if delivery.id != input.id {
                continue;
            }
            return if delivery.matches_input(&input) {
                Ok(AppendResult::Duplicate(delivery.sequence))
            } else {
                Err(MutationError::InvalidDelivery)
            };
        }
        let identity = delivery_identity(input.operation_id.as_ref(), input.payload.kind());
        match identity {
            DeliveryIdentity::None => {}
            DeliveryIdentity::Legacy => {
                if self.replay.is_closed() {
                    return Err(MutationError::ReplayExpired);
                }
            }
            DeliveryIdentity::Bound(bound) => {
                if bound.authority != OperationIdentityAuthority::Manager
                    || !self.replay.window(bound.source).admits(bound.epoch)
                    || !input.operation_identity_admitted
                {
                    return Err(MutationError::ReplayExpired);
                }
            }
        }
        let sequence = self.next_sequence;
        let next_sequence = sequence.checked_add(1).ok_or(MutationError::SequenceExhausted)?;
        let next_generation = self
            .generation
            .checked_add(1)
            .ok_or(MutationError::GenerationExhausted)?;
        let delivery = Delivery::from_input(sequence.get(), next_generation, input);
        if !delivery_admission_fits(&delivery) {
            return Err(MutationError::CapacityExceeded);
        }
        if self.deliveries.len() == MAX_DELIVERIES {
            let evicted = self.deliveries[0].clone();
            self.record_retention_loss(&evicted, Some(&delivery))?;
            mark_stale_cursors_for_eviction(&mut self.cursors, &evicted);
            self.deliveries.remove(0);
        }
        self.deliveries.push(delivery);
        self.next_sequence = next_sequence;
        self.generation = next_generation;
        if let DeliveryIdentity::Bound(bound) = identity {
            self.replay.note(bound);
        }
        Ok(AppendResult::Appended(sequence.get()))
    }

    /// Everything one reader has not been shown yet.
    ///
    /// A page covers one route only, so what another target is being told never
    /// takes up room in it.
    ///
    /// # Errors
    ///
    /// [`MutationError::StaleCursor`] when the record has moved on from the
    /// generation the reader expected, or when the reader lost something and
    /// has not yet said so.
    pub fn page_for_target(
        &self,
        consumer_id: &ConsumerId,
        target_id: &SessionId,
        expected_generation: Option<u64>,
        limit: PageLimit,
    ) -> Result<Page, MutationError> {
        if expected_generation.is_some_and(|generation| generation != self.generation) {
            return Err(MutationError::StaleCursor);
        }
        let stored = self.find_cursor(consumer_id, target_id, Projection::Human);
        let retention_gap = self.retention_gap_through(target_id, Projection::Human);
        let stale = stored.is_some_and(|cursor| cursor.stale);
        if retention_gap == 0 && stale {
            return Err(MutationError::StaleCursor);
        }
        let gap_pending = (stored.is_none() && retention_gap != 0) || stale;
        let acknowledged = if gap_pending {
            retention_gap
        } else {
            stored.map_or(0, |cursor| cursor.acknowledged_sequence)
        };
        let mut selected = Vec::new();
        let mut has_more = false;
        let mut through_sequence = acknowledged;
        for delivery in &self.deliveries {
            if delivery.sequence <= acknowledged || delivery.target_id != *target_id {
                continue;
            }
            if selected.len() == limit.get() {
                has_more = true;
                break;
            }
            selected.push(delivery.clone());
            through_sequence = delivery.sequence;
        }
        Ok(Page {
            generation: self.generation,
            deliveries: selected,
            through_sequence,
            has_more,
            retention_gap_through: gap_pending.then_some(retention_gap),
        })
    }

    /// Everything the parent's next turn should be shown, in record order.
    ///
    /// An unfinished message part ends the page, so nothing later can overtake
    /// the rest of what is still being handed over.
    ///
    /// # Errors
    ///
    /// [`MutationError::StaleCursor`] when the record has moved on from the
    /// generation the reader expected, or when the message the reader was
    /// halfway through is gone, and [`MutationError::InvalidDelivery`] when a
    /// retained delivery will not project at all.
    pub fn page_for_parent_turn(
        &self,
        consumer_id: &ConsumerId,
        target_id: &SessionId,
        expected_generation: Option<u64>,
        limit: PageLimit,
    ) -> Result<ParentPage, MutationError> {
        if expected_generation.is_some_and(|generation| generation != self.generation) {
            return Err(MutationError::StaleCursor);
        }
        let stored = self.find_cursor(consumer_id, target_id, Projection::ParentTurn);
        let retention_gap = self.retention_gap_through(target_id, Projection::ParentTurn);
        let stale = stored.is_some_and(|cursor| cursor.stale);
        if retention_gap == 0 && stale {
            return Err(MutationError::StaleCursor);
        }
        if (stored.is_none() && retention_gap != 0) || stale {
            let gap = own_parent_retention_gap(&self.session_id, target_id, retention_gap)?;
            return Ok(ParentPage {
                generation: self.generation,
                deliveries: vec![gap],
                through_sequence: retention_gap,
                has_more: has_parent_delivery_after(&self.deliveries, target_id, retention_gap),
            });
        }
        let acknowledged = stored.map_or(0, |cursor| cursor.acknowledged_sequence);
        let partial = stored.and_then(|cursor| cursor.partial);
        let mut awaiting_partial = partial.is_some();
        let mut selected = Vec::new();
        let mut has_more = false;
        let mut through_sequence = acknowledged;
        for delivery in &self.deliveries {
            if delivery.sequence <= acknowledged
                || delivery.target_id != *target_id
                || !Projection::ParentTurn.shows(delivery.payload.kind())
            {
                continue;
            }
            if awaiting_partial {
                if partial.is_none_or(|value| value.sequence.get() != delivery.sequence) {
                    continue;
                }
                awaiting_partial = false;
            }
            if selected.len() == limit.get() {
                has_more = true;
                break;
            }
            let start = partial
                .filter(|value| value.sequence.get() == delivery.sequence)
                .map_or(0, |value| value.offset.get());
            let part = own_parent_delivery_part(delivery, start)?;
            let more = matches!(&part.payload, ParentDeliveryPayload::Message(message) if message.more);
            through_sequence = part.sequence;
            selected.push(part);
            if more {
                has_more = true;
                break;
            }
        }
        if awaiting_partial {
            return Err(MutationError::StaleCursor);
        }
        Ok(ParentPage {
            generation: self.generation,
            deliveries: selected,
            through_sequence,
            has_more,
        })
    }

    /// Writes down how far one reader has got.
    ///
    /// Saying the same thing twice is safe.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidCursor`] when that sequence is not one this
    /// route carries, [`MutationError::StaleCursor`] when it is behind where the
    /// reader already was or does not make good what the reader lost, and
    /// [`MutationError::CapacityExceeded`] when the record has no room for
    /// another reader.
    pub fn acknowledge_target(
        &mut self,
        consumer_id: &ConsumerId,
        target_id: &SessionId,
        sequence: u64,
    ) -> Result<(), MutationError> {
        let projection = Projection::Human;
        if sequence >= self.next_sequence.get() {
            return Err(MutationError::InvalidCursor);
        }
        let retention_gap = self.retention_gap_through(target_id, projection);
        if let Some(index) = self.cursor_index(consumer_id, target_id, projection) {
            if self.cursors[index].stale {
                if !self.sequence_recovers_retention(target_id, projection, retention_gap, sequence) {
                    return Err(MutationError::StaleCursor);
                }
                let next_generation = self.next_generation()?;
                let cursor = &mut self.cursors[index];
                cursor.acknowledged_sequence = sequence;
                cursor.partial = None;
                cursor.stale = false;
                self.generation = next_generation;
                return Ok(());
            }
            let acknowledged = self.cursors[index].acknowledged_sequence;
            if sequence < acknowledged {
                return Err(MutationError::StaleCursor);
            }
            if sequence == acknowledged {
                return Ok(());
            }
            if !delivery_sequence_targets(&self.deliveries, sequence, target_id, projection) {
                return Err(MutationError::InvalidCursor);
            }
            let next_generation = self.next_generation()?;
            self.cursors[index].acknowledged_sequence = sequence;
            self.generation = next_generation;
            return Ok(());
        }
        if retention_gap != 0 {
            if !self.sequence_recovers_retention(target_id, projection, retention_gap, sequence) {
                return Err(MutationError::StaleCursor);
            }
            return self.recover_cursor(consumer_id, target_id, projection, sequence);
        }
        if self.cursors.len() == MAX_CONSUMERS {
            return Err(MutationError::CapacityExceeded);
        }
        let candidate = ConsumerCursor {
            consumer_id: consumer_id.clone(),
            target_id: target_id.clone(),
            projection,
            acknowledged_sequence: sequence,
            partial: None,
            stale: false,
        };
        if !self.cursor_admission_fits(&candidate) {
            return Err(MutationError::CapacityExceeded);
        }
        let next_generation = self.next_generation()?;
        if sequence != 0 && !delivery_sequence_targets(&self.deliveries, sequence, target_id, projection) {
            return Err(MutationError::InvalidCursor);
        }
        self.cursors.push(candidate);
        self.generation = next_generation;
        Ok(())
    }

    /// Writes down what the parent's turn took in.
    ///
    /// An acknowledgement has to name exactly the part the reader would have
    /// been handed next, which is what makes taking in half a message safe:
    /// the record decided where that half ended, so the reader cannot claim a
    /// different one.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidCursor`] when it does not name that part,
    /// [`MutationError::StaleCursor`] when the reader lost what it was reading,
    /// and [`MutationError::CapacityExceeded`] when the record has no room for
    /// another reader.
    pub fn acknowledge_parent_turn(
        &mut self,
        consumer_id: &ConsumerId,
        target_id: &SessionId,
        acknowledgement: &ParentAcknowledgement,
    ) -> Result<(), MutationError> {
        let projection = Projection::ParentTurn;
        if acknowledgement.sequence == 0 || acknowledgement.sequence >= self.next_sequence.get() {
            return Err(MutationError::InvalidCursor);
        }
        let index = self.cursor_index(consumer_id, target_id, projection);
        let retention_gap = self.retention_gap_through(target_id, projection);
        if acknowledgement.names_retention_gap() {
            if acknowledgement.sequence != retention_gap
                || acknowledgement.start_offset != 0
                || acknowledgement.end_offset != 0
                || acknowledgement.total_bytes != 0
            {
                return Err(MutationError::InvalidCursor);
            }
            if let Some(index) = index {
                let cursor = &self.cursors[index];
                if !cursor.stale {
                    return if cursor.acknowledged_sequence >= retention_gap {
                        Ok(())
                    } else {
                        Err(MutationError::InvalidCursor)
                    };
                }
            }
            return self.recover_cursor(consumer_id, target_id, projection, retention_gap);
        }
        if let Some(index) = index {
            if self.cursors[index].stale {
                return Err(MutationError::StaleCursor);
            }
            if parent_acknowledgement_already_applied(
                &self.deliveries,
                &self.cursors[index],
                target_id,
                acknowledgement,
            ) {
                return Ok(());
            }
        } else if retention_gap != 0 {
            return Err(MutationError::StaleCursor);
        }
        let expected =
            select_parent_delivery_part(&self.deliveries, target_id, index.map(|index| &self.cursors[index]))?
                .ok_or(MutationError::InvalidCursor)?;
        if !parent_acknowledgement_matches(&expected, acknowledgement) {
            return Err(MutationError::InvalidCursor);
        }
        let next_generation = self.next_generation()?;
        let more = matches!(&expected.payload, ParentDeliveryPayload::Message(message) if message.more);
        let partial = if more {
            Some(PartialMessage {
                sequence: NonZeroU64::new(acknowledgement.sequence).ok_or(MutationError::InvalidCursor)?,
                offset: NonZeroU64::new(acknowledgement.end_offset).ok_or(MutationError::InvalidCursor)?,
            })
        } else {
            None
        };
        if let Some(index) = index {
            let cursor = &mut self.cursors[index];
            if more {
                cursor.partial = partial;
            } else {
                cursor.acknowledged_sequence = acknowledgement.sequence;
                cursor.partial = None;
            }
            self.generation = next_generation;
            return Ok(());
        }
        if self.cursors.len() == MAX_CONSUMERS {
            return Err(MutationError::CapacityExceeded);
        }
        let candidate = ConsumerCursor {
            consumer_id: consumer_id.clone(),
            target_id: target_id.clone(),
            projection,
            acknowledged_sequence: if more { 0 } else { acknowledgement.sequence },
            partial,
            stale: false,
        };
        if !self.cursor_admission_fits(&candidate) {
            return Err(MutationError::CapacityExceeded);
        }
        self.cursors.push(candidate);
        self.generation = next_generation;
        Ok(())
    }

    /// Captures the reporting policy one unit of work asked for.
    ///
    /// Admitting the same work again replaces what was captured for it.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidNotification`] when the policy is not one this
    /// record will act on, [`MutationError::CapacityExceeded`] when there is no
    /// room for it, and [`MutationError::GenerationExhausted`] when the record
    /// can no longer be revised.
    pub fn upsert_work_notification(
        &mut self,
        work_id: OperationId,
        policy: NotificationPolicy,
        started_at_ms: UnixMillis,
    ) -> Result<(), MutationError> {
        if !policy.admissible() {
            return Err(MutationError::InvalidNotification);
        }
        let replacement = WorkNotification::starting(work_id, policy, started_at_ms)?;
        let next_generation = self.next_generation()?;
        if !self.work_admission_fits(&replacement) {
            return Err(MutationError::CapacityExceeded);
        }
        if let Some(existing) = self
            .work_notifications
            .iter_mut()
            .find(|work| work.work_id == replacement.work_id)
        {
            *existing = replacement;
            self.generation = next_generation;
            return Ok(());
        }
        self.compact_stopped_work_notifications();
        self.work_notifications.push(replacement);
        self.generation = next_generation;
        Ok(())
    }

    /// Drops the timers whose stopped state is already durable.
    pub fn compact_stopped_work_notifications(&mut self) {
        self.work_notifications.retain(|work| !work.stopped);
    }

    /// Stops every timer, answering how many were still running.
    pub fn stop_all_work_notifications(&mut self) -> usize {
        let mut changed = 0;
        for work in &mut self.work_notifications {
            if work.stop() {
                changed += 1;
            }
        }
        changed
    }

    /// The timer running under one unit of work.
    pub fn find_work_notification(&mut self, work_id: &OperationId) -> Option<&mut WorkNotification> {
        self.work_notifications.iter_mut().find(|work| &work.work_id == work_id)
    }

    /// Drops approval history that can no longer authorize anything.
    ///
    /// The newest answer is kept until a later change makes waking whoever
    /// asked safe, and anything still live is kept for good. Answers whether
    /// anything was dropped.
    pub fn compact_resolved_approvals(&mut self) -> bool {
        if self.approvals.len() <= 1 {
            return false;
        }
        let generation = self.generation;
        let keep = |approval: &Approval| {
            approval.is_live()
                || approval
                    .resolution
                    .revision()
                    .is_some_and(|revision| revision.get() == generation)
        };
        if self.approvals.iter().all(keep) {
            return false;
        }
        self.approvals.retain(keep);
        true
    }

    /// Throws the oldest delivery away, answering whether there was one.
    ///
    /// What is lost is written down as retention evidence first, so a reader
    /// that was behind it is told rather than silently skipped forward.
    ///
    /// # Errors
    ///
    /// [`MutationError::CapacityExceeded`] when there is no room to write that
    /// evidence down, which leaves the delivery where it is.
    pub fn evict_oldest_delivery(&mut self) -> Result<bool, MutationError> {
        let Some(evicted) = self.deliveries.first().cloned() else {
            return Ok(false);
        };
        self.record_retention_loss(&evicted, None)?;
        mark_stale_cursors_for_eviction(&mut self.cursors, &evicted);
        self.deliveries.remove(0);
        Ok(true)
    }

    /// Puts one approval in.
    ///
    /// Offering the same approval twice is a replay rather than a conflict: the
    /// digest says whether the id still stands for the same request.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidApproval`] when what it carries will not project,
    /// [`MutationError::ApprovalConflict`] when that id already stands for
    /// something else, [`MutationError::CapacityExceeded`] when there is no room
    /// for it, and [`MutationError::GenerationExhausted`] when the record can no
    /// longer be revised.
    pub fn register_approval(&mut self, input: ApprovalInput) -> Result<RegisterApproval, MutationError> {
        if !input.projection_fits() {
            return Err(MutationError::InvalidApproval);
        }
        let identity_fingerprint = input.identity_fingerprint();
        for approval in &self.approvals {
            if approval.id != input.id {
                continue;
            }
            return if approval.identity_fingerprint == identity_fingerprint {
                Ok(RegisterApproval::Replay)
            } else {
                Err(MutationError::ApprovalConflict)
            };
        }
        let next_generation = self.next_generation()?;
        let candidate = Approval::from_input(input);
        if !self.approval_admission_fits(&candidate) {
            return Err(MutationError::CapacityExceeded);
        }
        if self.approvals.len() == MAX_APPROVALS {
            let index = self
                .approvals
                .iter()
                .position(|approval| !approval.is_live())
                .ok_or(MutationError::CapacityExceeded)?;
            self.approvals.remove(index);
        }
        self.approvals.push(candidate);
        self.generation = next_generation;
        Ok(RegisterApproval::Registered)
    }

    /// The approval that id stands for.
    pub fn find_approval(&mut self, id: &OperationId) -> Option<&mut Approval> {
        self.approvals.iter_mut().find(|approval| &approval.id == id)
    }

    /// Answers every approval one child is still waiting on, without anybody
    /// having answered it.
    ///
    /// Answers how many were resolved.
    ///
    /// # Errors
    ///
    /// [`MutationError::GenerationExhausted`] when the record can no longer be
    /// revised.
    pub fn invalidate_pending_approvals(
        &mut self,
        child_id: &SessionId,
        invalidation: Invalidation,
        timestamp_ms: UnixMillis,
    ) -> Result<usize, MutationError> {
        let changed = self
            .approvals
            .iter()
            .filter(|approval| approval.resolution.is_pending() && approval.child_id == *child_id)
            .count();
        if changed == 0 {
            return Ok(0);
        }
        let revision = self.next_revision()?;
        for approval in &mut self.approvals {
            if !approval.resolution.is_pending() || approval.child_id != *child_id {
                continue;
            }
            approval.resolve(invalidation.status(), timestamp_ms, revision);
        }
        self.generation = revision.get();
        Ok(changed)
    }

    /// Writes one answer down, advancing the record.
    ///
    /// Only the answer and the revision are this record's business. Whether the
    /// approval may be answered at all is the caller's question, because the
    /// rules that decide it are about the request the approval stands for and
    /// not about the record holding it.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidApproval`] when no approval carries that id, or
    /// when the decision is a rejection rather than an answer.
    /// [`MutationError::ApprovalConflict`] when somebody already answered.
    /// [`MutationError::GenerationExhausted`] when the record can no longer be
    /// revised.
    pub fn apply_approval_decision(
        &mut self,
        id: &OperationId,
        decision: ApprovalDecision,
        timestamp_ms: UnixMillis,
    ) -> Result<(), MutationError> {
        let revision = self.next_revision()?;
        self.find_approval(id)
            .ok_or(MutationError::InvalidApproval)?
            .apply(decision, timestamp_ms, revision)?;
        self.generation = revision.get();
        Ok(())
    }

    /// Answers one approval nobody is going to answer, advancing the record.
    ///
    /// Unlike [`Self::apply_approval_decision`] this does not refuse an approval
    /// that is already resolved: a relationship approval that was allowed once
    /// can still go stale, and the caller is the one that knows whether this is
    /// that case.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidApproval`] when no approval carries that id.
    /// [`MutationError::GenerationExhausted`] when the record can no longer be
    /// revised.
    pub fn invalidate_approval(
        &mut self,
        id: &OperationId,
        invalidation: Invalidation,
        timestamp_ms: UnixMillis,
    ) -> Result<(), MutationError> {
        let revision = self.next_revision()?;
        self.find_approval(id).ok_or(MutationError::InvalidApproval)?.resolve(
            invalidation.status(),
            timestamp_ms,
            revision,
        );
        self.generation = revision.get();
        Ok(())
    }

    /// Marks one approval as spent by the change it stood for.
    ///
    /// The one resolved status that is not a refusal, so it is neither a
    /// decision nor an invalidation and goes through neither of those. Whether
    /// the approval was in a state that may be spent is the caller's question:
    /// what an approval stands for is not this record's business.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidApproval`] when no approval carries that id.
    /// [`MutationError::GenerationExhausted`] when the record can no longer be
    /// revised.
    pub fn consume_approval(&mut self, id: &OperationId, timestamp_ms: UnixMillis) -> Result<(), MutationError> {
        let revision = self.next_revision()?;
        self.find_approval(id).ok_or(MutationError::InvalidApproval)?.resolve(
            ResolvedStatus::Consumed,
            timestamp_ms,
            revision,
        );
        self.generation = revision.get();
        Ok(())
    }

    /// Answers every approval whose work has already ended.
    ///
    /// This is what a restart runs: an approval whose turn is gone from the
    /// queue can never be answered by anybody, and holding it pending would
    /// block the child for good. A relationship approval has no work behind it
    /// and stays pending. Answers how many were resolved.
    ///
    /// # Errors
    ///
    /// [`MutationError::GenerationExhausted`] when the record can no longer be
    /// revised.
    pub fn reconcile_pending_work_approvals(
        &mut self,
        child_id: &SessionId,
        queue: &[QueuedMessage],
        timestamp_ms: UnixMillis,
    ) -> Result<usize, MutationError> {
        let resolution = |approval: &Approval| {
            if !approval.resolution.is_pending() || approval.child_id != *child_id {
                return None;
            }
            Invalidation::for_work(queue, approval.subject.work_id()?)
        };
        let changed = self
            .approvals
            .iter()
            .filter(|approval| resolution(approval).is_some())
            .count();
        if changed == 0 {
            return Ok(0);
        }
        let revision = self.next_revision()?;
        for approval in &mut self.approvals {
            let Some(invalidation) = resolution(approval) else {
                continue;
            };
            approval.resolve(invalidation.status(), timestamp_ms, revision);
        }
        self.generation = revision.get();
        Ok(changed)
    }

    /// Hands the tree root the grants an "always" answer promised.
    ///
    /// Answers whether anything changed: a grant the root already covers is not
    /// a change, and neither is one covered by another grant in the same
    /// answer, so repeating an answer leaves the record alone.
    ///
    /// # Errors
    ///
    /// [`MutationError::CapacityExceeded`] when the record has no room for
    /// them, and [`MutationError::AuthorityExhausted`] or
    /// [`MutationError::GenerationExhausted`] when a number has run out.
    pub fn apply_always_grants(&mut self, grants: &AdmissionGrants) -> Result<bool, MutationError> {
        let mut authority = self.authority_grants.clone();
        let mut added = false;
        for grant in grants.as_slice() {
            added |= authority.allow_uncovered(grant.clone());
        }
        if !added {
            return Ok(false);
        }
        if !self.grant_admission_fits(&authority) {
            return Err(MutationError::CapacityExceeded);
        }
        let next_authority_generation = self
            .authority_generation
            .checked_add(1)
            .ok_or(MutationError::AuthorityExhausted)?;
        let next_generation = self.next_generation()?;
        self.authority_grants = authority;
        self.authority_generation = next_authority_generation;
        self.generation = next_generation;
        Ok(true)
    }

    /// How far eviction has run on one route.
    #[must_use]
    pub fn retention_gap_through(&self, target_id: &SessionId, projection: Projection) -> u64 {
        self.retention_targets
            .iter()
            .find(|target| target.target_id == *target_id)
            .map_or(0, |target| target.evicted_through(projection))
    }

    /// Where one reader has got to on one route.
    fn find_cursor(
        &self,
        consumer_id: &ConsumerId,
        target_id: &SessionId,
        projection: Projection,
    ) -> Option<&ConsumerCursor> {
        self.cursor_index(consumer_id, target_id, projection)
            .map(|index| &self.cursors[index])
    }

    /// Which cursor that is, for when it has to be changed.
    fn cursor_index(&self, consumer_id: &ConsumerId, target_id: &SessionId, projection: Projection) -> Option<usize> {
        self.cursors.iter().position(|cursor| {
            cursor.consumer_id == *consumer_id && cursor.target_id == *target_id && cursor.projection == projection
        })
    }

    /// Puts a reader back on a route it lost its place on.
    fn recover_cursor(
        &mut self,
        consumer_id: &ConsumerId,
        target_id: &SessionId,
        projection: Projection,
        sequence: u64,
    ) -> Result<(), MutationError> {
        let next_generation = self.next_generation()?;
        if let Some(index) = self.cursor_index(consumer_id, target_id, projection) {
            let cursor = &mut self.cursors[index];
            cursor.acknowledged_sequence = sequence;
            cursor.partial = None;
            cursor.stale = false;
            self.generation = next_generation;
            return Ok(());
        }
        if self.cursors.len() == MAX_CONSUMERS {
            return Err(MutationError::CapacityExceeded);
        }
        let candidate = ConsumerCursor {
            consumer_id: consumer_id.clone(),
            target_id: target_id.clone(),
            projection,
            acknowledged_sequence: sequence,
            partial: None,
            stale: false,
        };
        if !self.cursor_admission_fits(&candidate) {
            return Err(MutationError::CapacityExceeded);
        }
        self.cursors.push(candidate);
        self.generation = next_generation;
        Ok(())
    }

    /// Whether acknowledging this sequence makes good what a reader lost.
    fn sequence_recovers_retention(
        &self,
        target_id: &SessionId,
        projection: Projection,
        retention_gap: u64,
        sequence: u64,
    ) -> bool {
        if retention_gap == 0 || sequence < retention_gap {
            return false;
        }
        sequence == retention_gap || delivery_sequence_targets(&self.deliveries, sequence, target_id, projection)
    }

    /// Writes down that one route lost a delivery.
    fn record_retention_loss(
        &mut self,
        delivery: &Delivery,
        additional: Option<&Delivery>,
    ) -> Result<(), MutationError> {
        let parent_visible = Projection::ParentTurn.shows(delivery.payload.kind());
        if let Some(target) = self
            .retention_targets
            .iter_mut()
            .find(|target| target.target_id == delivery.target_id)
        {
            target.human_evicted_through = target.human_evicted_through.max(delivery.sequence);
            if parent_visible {
                target.parent_turn_evicted_through = target.parent_turn_evicted_through.max(delivery.sequence);
            }
            self.note_evicted_delivery_identity(delivery, additional);
            return Ok(());
        }
        if self.retention_targets.len() == MAX_RETENTION_TARGETS {
            return Err(MutationError::CapacityExceeded);
        }
        let candidate = RetentionTarget {
            target_id: delivery.target_id.clone(),
            human_evicted_through: delivery.sequence,
            parent_turn_evicted_through: if parent_visible { delivery.sequence } else { 0 },
        };
        if !self.retention_admission_fits(&candidate) {
            return Err(MutationError::CapacityExceeded);
        }
        self.retention_targets.push(candidate);
        self.note_evicted_delivery_identity(delivery, additional);
        Ok(())
    }

    /// Raises the replay floor to cover an operation whose delivery is gone.
    ///
    /// The floor may only rise as far as the oldest epoch still retained from
    /// the same issuer, because everything at or past that is still evidence
    /// the record holds.
    fn note_evicted_delivery_identity(&mut self, delivery: &Delivery, additional: Option<&Delivery>) {
        let identity = delivery_identity(delivery.operation_id.as_ref(), delivery.payload.kind());
        let bound = match identity {
            DeliveryIdentity::None => return,
            DeliveryIdentity::Legacy => {
                self.replay.close();
                return;
            }
            DeliveryIdentity::Bound(bound) => bound,
        };
        if bound.authority != OperationIdentityAuthority::Manager {
            self.replay.close();
            return;
        }
        let mut next = bound.epoch.saturating_add(1);
        let retained = self
            .deliveries
            .iter()
            .filter(|retained| retained.sequence != delivery.sequence)
            .chain(additional);
        for candidate in retained {
            let DeliveryIdentity::Bound(identity) =
                delivery_identity(candidate.operation_id.as_ref(), candidate.payload.kind())
            else {
                continue;
            };
            if identity.authority == OperationIdentityAuthority::Manager && identity.source == bound.source {
                next = next.min(identity.epoch);
            }
        }
        self.replay.note_evicted(bound.source, next);
    }

    /// One past the current generation.
    fn next_generation(&self) -> Result<u64, MutationError> {
        self.generation.checked_add(1).ok_or(MutationError::GenerationExhausted)
    }

    /// One past the current generation, as a revision to write on an answer.
    fn next_revision(&self) -> Result<NonZeroU64, MutationError> {
        NonZeroU64::MIN
            .checked_add(self.generation)
            .ok_or(MutationError::GenerationExhausted)
    }
}

/// What a delivery's operation id says about replaying it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveryIdentity {
    /// It carries no operation this record judges.
    None,
    /// It carries an id from before ids said who issued them.
    Legacy,
    /// It carries an id that says who issued it and when.
    Bound(BoundOperationIdentity),
}

/// What one delivery's operation id says about replaying it.
///
/// Only what a child said or reached is judged: an approval, a tool call, a
/// terminal state, or a report carries an operation id for correlation and
/// nothing that would replay.
fn delivery_identity(operation_id: Option<&OperationId>, kind: DeliveryKind) -> DeliveryIdentity {
    let Some(operation_id) = operation_id else {
        return DeliveryIdentity::None;
    };
    if let Some(bound) = BoundOperationIdentity::of(operation_id) {
        return DeliveryIdentity::Bound(bound);
    }
    match kind {
        DeliveryKind::Message | DeliveryKind::Milestone => DeliveryIdentity::Legacy,
        DeliveryKind::Approval | DeliveryKind::ToolActivity | DeliveryKind::Terminal | DeliveryKind::Interval => {
            DeliveryIdentity::None
        }
    }
}

/// Marks every reader that just lost something as having lost it.
///
/// A reader that is already past the delivery has not lost anything, unless it
/// was halfway through that very delivery.
fn mark_stale_cursors_for_eviction(cursors: &mut [ConsumerCursor], delivery: &Delivery) {
    for cursor in cursors {
        let partial_here = cursor
            .partial
            .is_some_and(|partial| partial.sequence.get() == delivery.sequence);
        if cursor.stale
            || (cursor.acknowledged_sequence >= delivery.sequence && !partial_here)
            || cursor.target_id != delivery.target_id
            || !cursor.projection.shows(delivery.payload.kind())
        {
            continue;
        }
        cursor.stale = true;
    }
}

/// Whether the message a reader is halfway through is still there to finish.
fn valid_partial_message_cursor(deliveries: &[Delivery], cursor: &ConsumerCursor) -> bool {
    let Some(partial) = cursor.partial else {
        return false;
    };
    if partial.sequence.get() <= cursor.acknowledged_sequence {
        return false;
    }
    let Some(delivery) = find_delivery_by_sequence(deliveries, partial.sequence.get()) else {
        return false;
    };
    if delivery.target_id != cursor.target_id || !Projection::ParentTurn.shows(delivery.payload.kind()) {
        return false;
    }
    let DeliveryPayload::Message(content) = &delivery.payload else {
        return false;
    };
    let text = content.as_str();
    usize::try_from(partial.offset.get()).is_ok_and(|offset| offset < text.len() && text.is_char_boundary(offset))
}

/// Whether that sequence is one this route carries.
fn delivery_sequence_targets(
    deliveries: &[Delivery],
    sequence: u64,
    target_id: &SessionId,
    projection: Projection,
) -> bool {
    find_delivery_by_sequence(deliveries, sequence)
        .is_some_and(|delivery| delivery.target_id == *target_id && projection.shows(delivery.payload.kind()))
}

/// The delivery with that sequence.
fn find_delivery_by_sequence(deliveries: &[Delivery], sequence: u64) -> Option<&Delivery> {
    deliveries.iter().find(|delivery| delivery.sequence == sequence)
}

/// Whether the parent has anything to be shown past that sequence.
fn has_parent_delivery_after(deliveries: &[Delivery], target_id: &SessionId, sequence: u64) -> bool {
    deliveries.iter().any(|delivery| {
        delivery.sequence > sequence
            && delivery.target_id == *target_id
            && Projection::ParentTurn.shows(delivery.payload.kind())
    })
}

/// The next part this reader would be handed.
///
/// # Errors
///
/// [`MutationError::StaleCursor`] when the message it was halfway through is
/// gone, and [`MutationError::InvalidDelivery`] when what it would be handed
/// will not project at all.
fn select_parent_delivery_part(
    deliveries: &[Delivery],
    target_id: &SessionId,
    cursor: Option<&ConsumerCursor>,
) -> Result<Option<ParentDeliveryPart>, MutationError> {
    let acknowledged = cursor.map_or(0, |cursor| cursor.acknowledged_sequence);
    let partial = cursor.and_then(|cursor| cursor.partial);
    for delivery in deliveries {
        if delivery.sequence <= acknowledged
            || delivery.target_id != *target_id
            || !Projection::ParentTurn.shows(delivery.payload.kind())
        {
            continue;
        }
        let start = match partial {
            Some(partial) if partial.sequence.get() == delivery.sequence => partial.offset.get(),
            Some(_) => continue,
            None => 0,
        };
        return own_parent_delivery_part(delivery, start).map(Some);
    }
    if partial.is_some() {
        return Err(MutationError::StaleCursor);
    }
    Ok(None)
}

/// Whether an acknowledgement names exactly this part.
fn parent_acknowledgement_matches(part: &ParentDeliveryPart, acknowledgement: &ParentAcknowledgement) -> bool {
    if part.sequence != acknowledgement.sequence || part.id != acknowledgement.delivery_id {
        return false;
    }
    match &part.payload {
        ParentDeliveryPayload::Message(message) => {
            message.offset == acknowledgement.start_offset
                && message.end_offset == acknowledgement.end_offset
                && message.total_bytes == acknowledgement.total_bytes
        }
        _ => acknowledgement.start_offset == 0 && acknowledgement.end_offset == 0 && acknowledgement.total_bytes == 0,
    }
}

/// Whether this acknowledgement has already been written down.
///
/// A message is taken in one part at a time, and the parts are decided by
/// walking it from the beginning, so an acknowledgement of a part that is
/// already behind the cursor is a repeat rather than a claim about a part the
/// record would never have handed out.
fn parent_acknowledgement_already_applied(
    deliveries: &[Delivery],
    cursor: &ConsumerCursor,
    target_id: &SessionId,
    acknowledgement: &ParentAcknowledgement,
) -> bool {
    let Some(delivery) = find_delivery_by_sequence(deliveries, acknowledgement.sequence) else {
        return false;
    };
    if delivery.id != acknowledgement.delivery_id
        || delivery.target_id != *target_id
        || !Projection::ParentTurn.shows(delivery.payload.kind())
    {
        return false;
    }
    let DeliveryPayload::Message(content) = &delivery.payload else {
        return cursor.acknowledged_sequence >= acknowledgement.sequence
            && acknowledgement.start_offset == 0
            && acknowledgement.end_offset == 0
            && acknowledgement.total_bytes == 0;
    };
    let text = content.as_str();
    if acknowledgement.total_bytes != text.len() as u64
        || acknowledgement.start_offset >= acknowledgement.end_offset
        || acknowledgement.end_offset > text.len() as u64
    {
        return false;
    }
    let (Ok(start), Ok(end)) = (
        usize::try_from(acknowledgement.start_offset),
        usize::try_from(acknowledgement.end_offset),
    ) else {
        return false;
    };
    if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return false;
    }
    let applied_through = if cursor.acknowledged_sequence >= acknowledgement.sequence {
        text.len()
    } else {
        match cursor.partial {
            Some(partial) if partial.sequence.get() == acknowledgement.sequence => {
                let Ok(offset) = usize::try_from(partial.offset.get()) else {
                    return false;
                };
                offset
            }
            _ => return false,
        }
    };
    let mut offset = 0;
    while offset < applied_through {
        let Some(part_end) = select_message_part_end(delivery, text, offset) else {
            return false;
        };
        if offset == start && part_end == end {
            return true;
        }
        if part_end <= offset || part_end > applied_through {
            return false;
        }
        offset = part_end;
    }
    false
}

/// Everything a ledger is made of, for rebuilding one that was persisted.
///
/// A ledger has thirteen parts and a constructor taking them one by one would
/// be unreadable, so the store hands them over together.
pub(crate) struct LedgerParts {
    pub(crate) session_id: SessionId,
    pub(crate) capacity_version: u64,
    pub(crate) generation: u64,
    pub(crate) next_sequence: NonZeroU64,
    pub(crate) deliveries: Vec<Delivery>,
    pub(crate) cursors: Vec<ConsumerCursor>,
    pub(crate) retention_targets: Vec<RetentionTarget>,
    pub(crate) work_notifications: Vec<WorkNotification>,
    pub(crate) approvals: Vec<Approval>,
    pub(crate) parent_turn_evicted_through: u64,
    pub(crate) authority_generation: u64,
    pub(crate) authority_grants: SessionGrants,
    pub(crate) replay: OperationReplay,
}

impl Ledger {
    /// The ledger these parts describe, without checking that it holds together.
    ///
    /// Reading a record is parse first and judge after: the store validates what
    /// it built, and a record that does not survive that is rejected whole.
    pub(crate) fn from_parts(parts: LedgerParts) -> Self {
        Self {
            session_id: parts.session_id,
            capacity_version: parts.capacity_version,
            generation: parts.generation,
            next_sequence: parts.next_sequence,
            deliveries: parts.deliveries,
            cursors: parts.cursors,
            retention_targets: parts.retention_targets,
            work_notifications: parts.work_notifications,
            approvals: parts.approvals,
            parent_turn_evicted_through: parts.parent_turn_evicted_through,
            authority_generation: parts.authority_generation,
            authority_grants: parts.authority_grants,
            replay: parts.replay,
        }
    }

    /// Declare which capacity contract this ledger is held to.
    ///
    /// Only the store sets this: a record earns the current contract by fitting
    /// inside it, and loses it again by not.
    pub(crate) const fn set_capacity_version(&mut self, version: u64) {
        self.capacity_version = version;
    }
}

#[cfg(test)]
mod tests;
