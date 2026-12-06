//! What a session is spending, while it is spending it.
//!
//! The ledger exists because billing is asynchronous. The runtime reserves an invocation
//! number before it makes a request, learns the generation's identity while the
//! answer streams back, and learns what it cost some time after that, from a
//! different endpoint. Between those three moments a person can quit, the
//! machine can lose power, or the gateway can answer in a way that proves
//! nothing either way. So the ledger's real job is not arithmetic: it is
//! knowing, at every moment, how much of its own account it can vouch for, and
//! saying so rather than reporting a total that looks authoritative and is not.
//!
//! Every path that loses track of something sets [`Completeness::Incomplete`]
//! and records an incident, and nothing ever sets it back. The one transition
//! that recovers is [`Completeness::Pending`] to [`Completeness::Complete`],
//! which happens only when the last generation the runtime was waiting on has been
//! accounted for.

pub use crate::session::constants::MAX_ACTIVE_INVOCATIONS;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::{Clock, Tracer, trace_log};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::tokens::Billing;
use trogonai_harness_types::{GenerationCost, GenerationId, GenerationRecord, GenerationTokens, HttpStatus};

use super::TRACE_SCOPE;
use crate::generation::record_codec::tokens_from_totals;
use crate::report::{
    self, BuildError, Completeness, Incident, IncidentKind, PendingMarker, SessionActivity, SessionModelSource,
    SessionSource, UsageTokens, build_session_snapshot, is_reportable,
};
use crate::session::constants::{MAX_IDENTIFIER_BYTES, MAX_MODELS, MAX_PENDING_GENERATIONS, MAX_PUBLICATION_BACKLOG};
use crate::session::publication::PublicationBatch;
use crate::session::usage::{
    GatewayOrigin, ModelAggregate, PendingGeneration, Sequence, Snapshot, SnapshotError, TeamName, append_incident,
    validate,
};

/// Why the ledger could not take something down.
///
/// Every one of these leaves the ledger unable to vouch for its own account, and
/// every one of them is reported rather than swallowed, because the caller is
/// the only one who knows whether the thing that was not recorded can be tried
/// again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    /// The ledger already holds as many rows of this kind as it may.
    #[error("the ledger holds as much as it may")]
    CapacityExceeded,
    /// A total no longer fits in the number that has to hold it.
    #[error("a usage total no longer fits")]
    Overflow,
    /// The session has made as many invocations as can be numbered.
    #[error("the session has made as many invocations as can be numbered")]
    SequenceOverflow,
    /// Two accounts of the same invocation, or of the same generation, disagree.
    #[error("two accounts of the same generation disagree")]
    ConflictingIdentity,
    /// What the gateway reported is not a generation record.
    #[error("what was reported is not a generation record")]
    InvalidRecord,
}

/// What one logical gateway invocation turned out to cost, in billing terms.
///
/// This is the question the ledger asks about every request that ends, and the
/// answers are ordered by how much they cost the runtime's confidence rather than by how
/// much they cost money. Only the first two leave the account intact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// It was proven that no billable generation was created.
    Unbilled,
    /// A generation identity came back and can be reconciled later.
    ObservedGeneration,
    /// The request succeeded and no usable generation identity came back.
    PossiblyBilledWithoutIdentity,
    /// The transport cannot say whether a billable generation was created.
    AmbiguousDelivery,
}

/// A session's running account of what it has spent.
///
/// The account itself is the [`Snapshot`] it writes down; what the ledger adds is the
/// invocations in flight and the clock the wall duration is counted from. The kept snapshot's
/// own wall duration stays zero: it is recounted from `active_started_at` whenever the ledger is
/// written down.
pub struct Ledger {
    clock: Arc<dyn Clock>,
    tracer: Tracer,
    state: Snapshot,
    active_started_at: Option<UnixMillis>,
    active: Vec<Sequence>,
    dirty: bool,
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ledger")
            .field("billing", &self.state.billing)
            .field("next_sequence", &self.state.next_sequence)
            .field("models", &self.state.models.len())
            .field("pending", &self.state.pending.len())
            .field("dirty", &self.dirty)
            .finish_non_exhaustive()
    }
}

impl Ledger {
    /// A ledger for a session that starts now and has spent nothing.
    ///
    /// Everything is complete because there is nothing yet that could be
    /// missing, which is the difference between this and [`Self::legacy`].
    #[must_use]
    pub fn fresh(clock: Arc<dyn Clock>) -> Self {
        Self::starting(clock, Snapshot::fresh())
    }

    /// A ledger for a session that predates usage accounting.
    ///
    /// Nothing is complete and nothing ever becomes complete: whatever this
    /// session spent before the runtime started counting is gone, and a report that
    /// showed a total would be showing the part the runtime happened to see.
    #[must_use]
    pub fn legacy(clock: Arc<dyn Clock>) -> Self {
        Self::starting(clock, Snapshot::legacy())
    }

    fn starting(clock: Arc<dyn Clock>, state: Snapshot) -> Self {
        Self {
            clock,
            tracer: Tracer::disabled(),
            state,
            active_started_at: None,
            active: Vec::new(),
            dirty: false,
        }
    }

    /// The same ledger, recording what it loses track of.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Empties the ledger back to a fresh session's.
    pub fn reset_fresh(&mut self) {
        self.reset(Snapshot::fresh());
    }

    /// Empties the ledger back to a legacy session's.
    pub fn reset_legacy(&mut self) {
        self.reset(Snapshot::legacy());
    }

    /// Counts a restored session's wall clock from when it was created.
    ///
    /// A moment in the future, or none at all, is left alone: the ledger would
    /// rather keep saying it cannot account for the wall clock than start
    /// counting from a time that has not happened.
    pub fn restore_legacy_wall_duration(&mut self, session_started_at: UnixMillis) {
        let now = self.now();
        if session_started_at.as_millis() <= 0 || session_started_at > now {
            return;
        }
        self.state.wall_duration_complete = true;
        self.active_started_at = Some(session_started_at);
    }

    /// Numbers the next gateway invocation, before anything is sent.
    ///
    /// The number is taken first so that a request the runtime never hears back about
    /// still leaves a hole the ledger can see. Whoever takes one is obliged to
    /// hand it back through [`Self::finish_invocation`] or
    /// [`Self::finish_observed_invocation`].
    ///
    /// # Errors
    ///
    /// [`LedgerError::CapacityExceeded`] when too many are already in flight,
    /// and [`LedgerError::SequenceOverflow`] when there are no numbers left.
    pub fn reserve_invocation(&mut self) -> Result<Sequence, LedgerError> {
        if self.active_started_at.is_none() {
            self.active_started_at = Some(self.now());
        }
        let sequence = self.state.next_sequence;
        if self.active.len() == MAX_ACTIVE_INVOCATIONS {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage invocation reservation failed reason=active_capacity limit={MAX_ACTIVE_INVOCATIONS}"
            );
            return Err(LedgerError::CapacityExceeded);
        }
        let Some(next) = sequence.get().checked_add(1).and_then(Sequence::new) else {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage invocation reservation failed reason=sequence_overflow sequence={}",
                sequence.get()
            );
            return Err(LedgerError::SequenceOverflow);
        };
        self.state.next_sequence = next;
        self.active.push(sequence);
        self.dirty = true;
        Ok(sequence)
    }

    /// Hands back an invocation number, saying what became of the request.
    pub fn finish_invocation(&mut self, sequence: Sequence, duration: Duration, outcome: DeliveryOutcome) {
        self.settle(sequence, duration, outcome);
    }

    /// Hands back an invocation number along with the generation it produced.
    ///
    /// The generation is only written down if the invocation was one the ledger
    /// was waiting for; an answer to a number nobody reserved says the ledger
    /// has already lost track, and adding to it would not help.
    ///
    /// # Errors
    ///
    /// [`LedgerError::ConflictingIdentity`] when this contradicts something
    /// already recorded, and [`LedgerError::CapacityExceeded`] when there is no
    /// room to wait for another generation.
    pub fn finish_observed_invocation(
        &mut self,
        sequence: Sequence,
        duration: Duration,
        outcome: DeliveryOutcome,
        id: &GenerationId,
        origin: &GatewayOrigin,
        team: Option<&TeamName>,
    ) -> Result<(), LedgerError> {
        if !self.settle(sequence, duration, outcome) {
            return Ok(());
        }
        self.observe_generation(sequence, id, origin, team)
    }

    /// Takes the gateway's account of one generation into the totals.
    ///
    /// An account for a generation the ledger is not waiting on is dropped
    /// rather than added, which is what makes this safe to call twice with the
    /// same record: reconciliation retries, and a record that has already
    /// settled must not be counted a second time.
    ///
    /// # Errors
    ///
    /// [`LedgerError::InvalidRecord`] when the record is not one a report could
    /// print, [`LedgerError::CapacityExceeded`] when there is no room for
    /// another model row, and [`LedgerError::Overflow`] when a total stops
    /// fitting.
    pub fn apply_generation(&mut self, record: &GenerationRecord) -> Result<(), LedgerError> {
        self.settle_generation(record, Settlement::Unpublished)
    }

    /// The same, for a record the profile ledger has already accepted.
    ///
    /// The backlog exists to survive a crash between publishing a fact and
    /// counting it, so the copy it holds is dropped once the fact is counted.
    /// It is dropped in the other direction too: a record nothing is waiting on
    /// any more has already been settled, and a backlog entry that outlives its
    /// generation would be replayed by every later flush.
    ///
    /// # Errors
    ///
    /// The same as [`Self::apply_generation`].
    pub fn settle_published_generation(&mut self, record: &GenerationRecord) -> Result<(), LedgerError> {
        self.settle_generation(record, Settlement::Published)
    }

    /// Takes one generation into the totals, knowing where its fact stands.
    fn settle_generation(&mut self, record: &GenerationRecord, settlement: Settlement) -> Result<(), LedgerError> {
        if !is_reportable(record) {
            return Err(LedgerError::InvalidRecord);
        }
        let Some(pending_index) = self.state.pending.iter().position(|entry| entry.id == record.id) else {
            if settlement == Settlement::Published {
                self.remove_publication_backlog(&record.id);
            }
            return Ok(());
        };
        let pending_sequence = self.state.pending[pending_index].sequence;

        let model_index = self.state.models.iter().position(|model| model.model == record.model);
        if model_index.is_none()
            && (self.state.models.len() >= MAX_MODELS || !self.model_name_fits(pending_index, record)?)
        {
            return Err(self.lose(LedgerError::CapacityExceeded));
        }

        let Ok(session) = Spend::of_session(&self.state).plus(record) else {
            return Err(self.lose(LedgerError::Overflow));
        };

        if let Some(index) = model_index {
            add_record_to_model(&mut self.state.models[index], record, pending_sequence)?;
        } else {
            let mut model = ModelAggregate {
                model: record.model.clone(),
                first_sequence: pending_sequence,
                cost: GenerationCost::FREE,
                tokens: UsageTokens::COUNTED_ZERO,
                request_count: Some(0),
                billable_web_search_calls: 0,
            };
            add_record_to_model(&mut model, record, pending_sequence)?;
            self.state.models.push(model);
        }
        self.state.models.sort_by_key(|model| model.first_sequence);

        self.state.cost = session.cost;
        self.state.tokens = session.tokens;
        self.state.request_count = session.requests;
        self.state.billable_web_search_calls = session.web_search_calls;

        self.state.pending.remove(pending_index);
        if settlement == Settlement::Published {
            self.remove_publication_backlog(&record.id);
        }
        if self.state.billing == Completeness::Pending && self.state.pending.is_empty() {
            self.state.billing = Completeness::Complete;
        }
        self.dirty = true;
        Ok(())
    }

    /// Takes the account the stream itself carried into the totals.
    ///
    /// A gateway that prices the turn on the stream saves the ledger a second
    /// request, so this is the fast path that keeps a session's cost current
    /// without waiting for reconciliation.
    ///
    /// # Errors
    ///
    /// The same as [`Self::apply_generation`], plus [`LedgerError::InvalidRecord`]
    /// when the counts contradict each other.
    pub fn apply_gateway_billing(&mut self, id: &GenerationId, billing: &Billing) -> Result<(), LedgerError> {
        self.apply_generation(&billed_record(id, billing)?)
    }

    /// Counts lines a committed edit added and removed.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Overflow`], after which the line counts are known to be
    /// short and say so.
    pub fn record_committed_lines(&mut self, additions: u64, deletions: u64) -> Result<(), LedgerError> {
        self.dirty = true;
        let (Some(added), Some(removed)) = (
            self.state.lines_added.checked_add(additions),
            self.state.lines_removed.checked_add(deletions),
        ) else {
            self.state.code_complete = false;
            return Err(LedgerError::Overflow);
        };
        self.state.lines_added = added;
        self.state.lines_removed = removed;
        Ok(())
    }

    /// The ledger as it stands, for writing down.
    ///
    /// An invocation still in flight makes the whole snapshot incomplete rather
    /// than merely unfinished, because a crash right now would leave a request
    /// whose billing nobody ever hears about.
    pub fn snapshot(&mut self) -> Snapshot {
        let now = self.now();
        let started = *self.active_started_at.get_or_insert(now);
        let idle = self.active.is_empty();
        Snapshot {
            billing: if idle {
                self.state.billing
            } else {
                Completeness::Incomplete
            },
            api_duration_complete: self.state.api_duration_complete && idle,
            wall_duration: now.since(started).unwrap_or(Duration::ZERO),
            ..self.state.clone()
        }
    }

    /// The ledger as the shared usage report shows it.
    ///
    /// # Errors
    ///
    /// [`BuildError`] when the ledger holds something a report cannot print.
    pub fn report_snapshot(&mut self) -> Result<report::Snapshot, BuildError> {
        let taken = self.snapshot();
        let snapshot_time = UnixMillis::new(self.now().as_millis().max(0));
        let wall_millis = i64::try_from(taken.wall_duration.as_millis()).unwrap_or_else(|_| snapshot_time.as_millis());
        let models: Vec<SessionModelSource> = taken
            .models
            .iter()
            .map(|model| SessionModelSource {
                model: model.model.clone(),
                tokens: model.tokens,
                requests: model.request_count,
                cost: model.cost,
            })
            .collect();
        build_session_snapshot(&SessionSource {
            snapshot_time,
            session_started_at: UnixMillis::new(snapshot_time.as_millis().saturating_sub(wall_millis).max(0)),
            completeness: taken.billing,
            tokens: taken.tokens,
            requests: taken.request_count,
            cost: taken.cost,
            models: &models,
            activity: SessionActivity {
                api_duration_complete: taken.api_duration_complete,
                wall_duration_complete: taken.wall_duration_complete,
                code_complete: taken.code_complete,
                api_duration: taken.api_duration,
                wall_duration: taken.wall_duration,
                lines_added: taken.lines_added,
                lines_removed: taken.lines_removed,
            },
        })
    }

    /// Puts a written-down ledger back, as the session it belongs to reopens.
    ///
    /// The stored wall clock is deliberately dropped and recounted from when the
    /// session was created, because the stored value already covers that same
    /// stretch and adding it would bill the time twice.
    ///
    /// # Errors
    ///
    /// [`SnapshotError`] when what was stored does not add up, in which case the
    /// ledger is left exactly as it was.
    pub fn restore(&mut self, source: &Snapshot, session_started_at: Option<UnixMillis>) -> Result<(), SnapshotError> {
        validate(source)?;
        let now = self.now();
        self.state = Snapshot {
            wall_duration: Duration::ZERO,
            ..source.clone()
        };
        self.active_started_at = Some(match session_started_at {
            Some(started) if started.as_millis() > 0 && started <= now => started,
            _ => {
                self.state.wall_duration_complete = false;
                now
            }
        });
        self.active.clear();
        self.dirty = false;
        Ok(())
    }

    /// Whether the ledger holds anything that has not been written down.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Says the ledger has been written down, if this is what was written.
    ///
    /// The comparison is what makes this safe: a checkpoint takes time, and
    /// anything that happened while it was being written must leave the ledger
    /// dirty. The wall clock is the one field not compared, because it moves on
    /// its own and would make every ledger permanently dirty.
    pub fn mark_clean(&mut self, persisted: &Snapshot) {
        if !self.active.is_empty() {
            return;
        }
        // Destructured so a field added to the snapshot cannot be left out of the comparison.
        let Snapshot {
            billing,
            api_duration_complete,
            wall_duration_complete,
            code_complete,
            next_sequence,
            settled_through_sequence,
            api_duration,
            wall_duration: _,
            cost,
            tokens,
            request_count,
            billable_web_search_calls,
            lines_added,
            lines_removed,
            models,
            pending,
            publication_backlog,
            incidents,
        } = persisted;
        let state = &self.state;
        if state.billing == *billing
            && state.api_duration_complete == *api_duration_complete
            && state.wall_duration_complete == *wall_duration_complete
            && state.code_complete == *code_complete
            && state.next_sequence == *next_sequence
            && state.settled_through_sequence == *settled_through_sequence
            && state.api_duration == *api_duration
            && state.cost == *cost
            && state.tokens == *tokens
            && state.request_count == *request_count
            && state.billable_web_search_calls == *billable_web_search_calls
            && state.lines_added == *lines_added
            && state.lines_removed == *lines_removed
            && state.models == *models
            && state.pending == *pending
            && state.publication_backlog == *publication_backlog
            && state.incidents == *incidents
        {
            self.dirty = false;
        }
    }

    /// Says an edit's line counts were never seen.
    pub fn mark_code_incomplete(&mut self) {
        self.state.code_complete = false;
        self.dirty = true;
    }

    /// Says something was billed that the ledger will never account for.
    pub fn mark_billing_incomplete(&mut self) {
        let occurred_at = UnixMillis::new(self.now().as_millis().max(0));
        self.record_incident(occurred_at);
    }

    /// Gives up on a generation whose account can never be recovered.
    ///
    /// The moment recorded is when the runtime first saw the generation, not now, so a
    /// report of the window it belonged to is the one that shows the gap.
    pub fn reject_pending_generation(&mut self, id: &GenerationId) {
        if let Some(index) = self.state.pending.iter().position(|entry| &entry.id == id) {
            let removed = self.state.pending.remove(index);
            let occurred_at = removed.observed_at.unwrap_or_else(|| self.now());
            self.record_incident(occurred_at);
        } else {
            self.distrust();
        }
    }

    /// Keeps a copy of a fact the profile ledger has not accepted yet.
    ///
    /// Only for a generation the session is still waiting on. Once a generation
    /// has settled its cost is already in the totals, and a fact staged after
    /// that would be published again on the next flush with nothing left to
    /// settle it against.
    ///
    /// Staging the same fact twice is how a retry looks and is not an error.
    /// Staging a *different* fact under the same identity is: two accounts of
    /// one generation disagree, and the ledger cannot tell which one the
    /// profile will end up holding.
    ///
    /// # Errors
    ///
    /// [`LedgerError::ConflictingIdentity`] when a different fact is already
    /// staged under this identity, and [`LedgerError::CapacityExceeded`] when
    /// the backlog is full. Both leave the ledger unable to vouch for its total,
    /// because the fact is now neither published nor recoverable.
    pub fn stage_publication_backlog(&mut self, record: &GenerationRecord) -> Result<(), LedgerError> {
        if !self.state.pending.iter().any(|entry| entry.id == record.id) {
            return Ok(());
        }
        let staged = self
            .state
            .publication_backlog
            .iter()
            .find(|staged| staged.id == record.id);
        let refusal = match staged {
            Some(staged) if staged == record => return Ok(()),
            Some(_) => (LedgerError::ConflictingIdentity, "conflicts"),
            None if self.state.publication_backlog.len() == MAX_PUBLICATION_BACKLOG => {
                (LedgerError::CapacityExceeded, "backlog full")
            }
            None => {
                self.state.publication_backlog.push(record.clone());
                self.dirty = true;
                return Ok(());
            }
        };
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "usage profile publication {} id={}",
            refusal.1,
            record.id.as_str()
        );
        self.record_incident(created_at(record));
        Err(refusal.0)
    }

    /// Everything the profile ledger is owed right now.
    ///
    /// Taking the batch is what stamps a pending generation with the moment it
    /// was first offered to the profile, so the report of the window it belongs
    /// to shows it as outstanding rather than as never having existed. That
    /// stamp is part of the ledger, which is why this needs `&mut self` and why
    /// the batch says whether it changed anything worth writing down.
    pub fn snapshot_profile_publications(&mut self) -> PublicationBatch {
        let observed_at = self.now();
        let mut checkpoint_changed = false;
        let pending = self
            .state
            .pending
            .iter_mut()
            .map(|entry| {
                checkpoint_changed |= entry.observed_at.is_none();
                PendingMarker {
                    id: entry.id.clone(),
                    observed_at: *entry.observed_at.get_or_insert(observed_at),
                }
            })
            .collect();
        self.dirty |= checkpoint_changed;
        PublicationBatch {
            pending,
            incidents: self.state.incidents.clone(),
            facts: self.state.publication_backlog.clone(),
            checkpoint_changed,
        }
    }

    /// Gives up on a fact the profile ledger took but the totals could not.
    ///
    /// The cost is lost either way, so the backlog copy goes too: keeping it
    /// would republish a fact the profile already holds on every later flush,
    /// and the ledger has already stopped claiming a total it can stand behind.
    pub fn abandon_publication(&mut self, record: &GenerationRecord) {
        self.record_incident(created_at(record));
        self.remove_publication_backlog(&record.id);
    }

    /// Drops the staged fact for one generation, if there is one.
    pub fn remove_publication_backlog(&mut self, id: &GenerationId) {
        if let Some(index) = self
            .state
            .publication_backlog
            .iter()
            .position(|staged| &staged.id == id)
        {
            self.state.publication_backlog.remove(index);
            self.dirty = true;
        }
    }

    /// Drops one incident the profile ledger has taken over holding.
    ///
    /// An incident is a moment, not a count, so the first entry that names the
    /// same moment and the same loss is the one removed: two of them would be
    /// the same fact written twice.
    pub fn remove_incident(&mut self, incident: Incident) {
        if let Some(index) = self.state.incidents.iter().position(|existing| *existing == incident) {
            self.state.incidents.remove(index);
            self.dirty = true;
        }
    }

    /// The facts the profile ledger has not accepted yet.
    #[must_use]
    pub fn publication_backlog(&self) -> &[GenerationRecord] {
        &self.state.publication_backlog
    }

    /// The generations still waiting to be accounted for.
    #[must_use]
    pub fn pending(&self) -> &[PendingGeneration] {
        &self.state.pending
    }

    /// How much of its own account the ledger can vouch for right now.
    #[must_use]
    pub const fn billing(&self) -> Completeness {
        self.state.billing
    }

    /// Takes an invocation number back, and says whether it was one in flight.
    ///
    /// A number that was never handed out, or was handed back already, means the
    /// ledger's account of what is in flight is wrong; the first case is loud
    /// because it also means the durations are short, and the second is silent
    /// because the first hand-back already did the accounting.
    fn settle(&mut self, sequence: Sequence, duration: Duration, outcome: DeliveryOutcome) -> bool {
        if sequence >= self.state.next_sequence {
            self.lose_api_duration();
            return false;
        }
        let Some(index) = self.active.iter().position(|active| *active == sequence) else {
            return false;
        };
        self.active.swap_remove(index);
        let Some(api_duration) = self.state.api_duration.checked_add(duration) else {
            self.lose_api_duration();
            return false;
        };
        self.state.api_duration = api_duration;
        if matches!(
            outcome,
            DeliveryOutcome::PossiblyBilledWithoutIdentity | DeliveryOutcome::AmbiguousDelivery
        ) {
            let occurred_at = self.now();
            self.record_incident(occurred_at);
        }
        if self.active.is_empty() {
            self.state.settled_through_sequence = self.state.next_sequence.get() - 1;
        }
        self.dirty = true;
        true
    }

    fn lose_api_duration(&mut self) {
        self.state.api_duration_complete = false;
        self.distrust();
    }

    /// Starts waiting on a generation the gateway named.
    fn observe_generation(
        &mut self,
        sequence: Sequence,
        id: &GenerationId,
        origin: &GatewayOrigin,
        team: Option<&TeamName>,
    ) -> Result<(), LedgerError> {
        for entry in &self.state.pending {
            let same_id = &entry.id == id;
            if entry.sequence == sequence && !same_id {
                return Err(self.lose(LedgerError::ConflictingIdentity));
            }
            if same_id {
                if entry.sequence != sequence || &entry.origin != origin || entry.team.as_ref() != team {
                    return Err(self.lose(LedgerError::ConflictingIdentity));
                }
                return Ok(());
            }
        }
        if self.state.pending.len() >= MAX_PENDING_GENERATIONS {
            return Err(self.lose(LedgerError::CapacityExceeded));
        }
        let added = id.as_str().len() + origin.as_str().len() + team.map_or(0, |team| team.as_str().len());
        let Some(next_identifier_bytes) = self.identifier_bytes().checked_add(added) else {
            return Err(self.lose(LedgerError::Overflow));
        };
        if next_identifier_bytes > MAX_IDENTIFIER_BYTES {
            return Err(self.lose(LedgerError::CapacityExceeded));
        }

        let observed_at = self.now();
        self.state.pending.push(PendingGeneration {
            id: id.clone(),
            sequence,
            origin: origin.clone(),
            team: team.cloned(),
            observed_at: Some(observed_at),
        });
        if self.state.billing == Completeness::Complete {
            self.state.billing = Completeness::Pending;
        }
        self.dirty = true;
        Ok(())
    }

    /// Whether settling this pending generation leaves room for its model's name.
    fn model_name_fits(&mut self, pending_index: usize, record: &GenerationRecord) -> Result<bool, LedgerError> {
        let released = pending_bytes(&self.state.pending[pending_index]);
        let Some(next) = self
            .identifier_bytes()
            .saturating_sub(released)
            .checked_add(record.model.as_str().len())
        else {
            return Err(self.lose(LedgerError::Overflow));
        };
        Ok(next <= MAX_IDENTIFIER_BYTES)
    }

    fn identifier_bytes(&self) -> usize {
        let models = self.state.models.iter().map(|model| model.model.as_str().len());
        let pending = self.state.pending.iter().map(pending_bytes);
        let backlog = (self.state.publication_backlog.iter())
            .map(|record| record.id.as_str().len().saturating_add(record.model.as_str().len()));
        models.chain(pending).chain(backlog).fold(0, usize::saturating_add)
    }

    /// Notes a moment the account broke, and that billing can no longer be vouched for.
    fn record_incident(&mut self, occurred_at: UnixMillis) {
        let incident = Incident {
            occurred_at,
            kind: IncidentKind::Incomplete,
        };
        let _ = append_incident(&mut self.state.incidents, incident);
        self.distrust();
    }

    fn reset(&mut self, state: Snapshot) {
        if !self.state.pending.is_empty() || !self.active.is_empty() {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage reset drops live state pending={} active={}",
                self.state.pending.len(),
                self.active.len()
            );
        }
        self.state = state;
        self.active_started_at = Some(self.now());
        self.active.clear();
        self.dirty = false;
    }

    /// Stops vouching for billing, which is a change worth writing down.
    fn distrust(&mut self) {
        self.state.billing = Completeness::Incomplete;
        self.dirty = true;
    }

    /// Stops vouching for billing, handing the reason back for the caller.
    fn lose(&mut self, error: LedgerError) -> LedgerError {
        self.distrust();
        error
    }

    fn now(&self) -> UnixMillis {
        UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0))
    }
}

/// Where a generation's fact stands with the profile ledger as it settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settlement {
    /// Not yet published: the backlog keeps its copy.
    Unpublished,
    /// Already published: the backlog's copy goes.
    Published,
}

/// When the gateway says a generation happened, as the ledger keeps moments.
fn created_at(record: &GenerationRecord) -> UnixMillis {
    UnixMillis::new(record.created_at.as_millis())
}

/// The identifier bytes one pending generation holds.
fn pending_bytes(pending: &PendingGeneration) -> usize {
    let team = pending.team.as_ref().map_or(0, |team| team.as_str().len());
    (pending.id.as_str().len())
        .saturating_add(pending.origin.as_str().len())
        .saturating_add(team)
}

/// The record a stream's own billing block describes.
///
/// The gateway reports the input total with its cache halves folded in, so the
/// uncached prompt is recovered the same way the record parser recovers it.
/// Counts that cannot be taken apart that way are counts that contradict
/// themselves, and they are refused rather than added to a total whose field
/// names would then be wrong.
fn billed_record(id: &GenerationId, billing: &Billing) -> Result<GenerationRecord, LedgerError> {
    let tokens = tokens_from_totals(
        billing.input_tokens,
        billing.output_tokens,
        billing.cache_read_tokens,
        billing.cache_write_tokens,
        billing.reasoning_tokens,
    );
    let (Some(tokens), Some(cost)) = (tokens, GenerationCost::new(billing.total_cost)) else {
        return Err(LedgerError::InvalidRecord);
    };
    Ok(GenerationRecord {
        id: id.clone(),
        created_at: billing.created_at,
        model: billing.model.clone(),
        cost,
        tokens,
        billable_web_search_calls: billing.billable_web_search_calls,
    })
}

/// One gateway request, from the number it was given to what it turned out to cost.
///
/// A caller with no ledger simply does not begin an observation, so every observation in
/// existence names a real invocation.
#[derive(Debug)]
pub struct GatewayObservation {
    sequence: Sequence,
    started_at: UnixMillis,
}

impl GatewayObservation {
    /// Reserves an invocation number before the request goes out.
    ///
    /// # Errors
    ///
    /// Whatever [`Ledger::reserve_invocation`] answers.
    pub fn begin(ledger: &mut Ledger) -> Result<Self, LedgerError> {
        Ok(Self {
            sequence: ledger.reserve_invocation()?,
            started_at: ledger.now(),
        })
    }

    /// The request never produced a response worth reading.
    pub fn fail(self, ledger: &mut Ledger, outcome: DeliveryOutcome) {
        let elapsed = self.elapsed(ledger);
        ledger.finish_invocation(self.sequence, elapsed, outcome);
    }

    /// The request finished, with this status and this completion.
    ///
    /// # Errors
    ///
    /// Whatever [`Ledger::finish_observed_invocation`] answers.
    pub fn complete(
        self,
        ledger: &mut Ledger,
        status: HttpStatus,
        completion: &ProviderCompletion,
        origin: &GatewayOrigin,
        team: Option<&TeamName>,
    ) -> Result<(), LedgerError> {
        let delivery = if completion.delivery_ambiguous {
            DeliveryOutcome::AmbiguousDelivery
        } else if !status.is_ok() {
            DeliveryOutcome::Unbilled
        } else if completion.generation_metadata_invalid || completion.generation_id.is_none() {
            DeliveryOutcome::PossiblyBilledWithoutIdentity
        } else {
            DeliveryOutcome::ObservedGeneration
        };

        let elapsed = self.elapsed(ledger);
        let sequence = self.sequence.get();

        let Some(id) = &completion.generation_id else {
            ledger.finish_invocation(self.sequence, elapsed, delivery);
            if delivery == DeliveryOutcome::PossiblyBilledWithoutIdentity {
                trace_log!(
                    ledger.tracer,
                    TRACE_SCOPE,
                    "usage billing incomplete sequence={sequence} reason=generation_identity_missing"
                );
            }
            return Ok(());
        };

        if completion.generation_metadata_invalid || !status.is_ok() {
            ledger.finish_invocation(self.sequence, elapsed, delivery);
            trace_log!(
                ledger.tracer,
                TRACE_SCOPE,
                "usage generation ignored sequence={sequence} status={} metadata_invalid={}",
                status.code(),
                completion.generation_metadata_invalid
            );
            return Ok(());
        }

        ledger.finish_observed_invocation(self.sequence, elapsed, delivery, id, origin, team)?;
        trace_log!(
            ledger.tracer,
            TRACE_SCOPE,
            "usage generation queued sequence={sequence} id={}",
            id.as_str()
        );

        if let Some(billing) = &completion.billing {
            match ledger.apply_gateway_billing(id, billing) {
                Ok(()) => trace_log!(
                    ledger.tracer,
                    TRACE_SCOPE,
                    "usage stream billing settled sequence={sequence} id={}",
                    id.as_str()
                ),
                Err(error) => trace_log!(
                    ledger.tracer,
                    TRACE_SCOPE,
                    "usage stream billing apply failed id={} reason={error}",
                    id.as_str()
                ),
            }
        }
        Ok(())
    }

    fn elapsed(&self, ledger: &Ledger) -> Duration {
        ledger.now().since(self.started_at).unwrap_or(Duration::ZERO)
    }
}

/// The running totals a generation adds to.
#[derive(Debug, Clone, Copy)]
struct Spend {
    cost: GenerationCost,
    tokens: UsageTokens,
    requests: Option<u64>,
    web_search_calls: u64,
}

impl Spend {
    const fn of_session(snapshot: &Snapshot) -> Self {
        Self {
            cost: snapshot.cost,
            tokens: snapshot.tokens,
            requests: snapshot.request_count,
            web_search_calls: snapshot.billable_web_search_calls,
        }
    }

    const fn of_model(model: &ModelAggregate) -> Self {
        Self {
            cost: model.cost,
            tokens: model.tokens,
            requests: model.request_count,
            web_search_calls: model.billable_web_search_calls,
        }
    }

    /// The totals with one more generation, or a total that stopped fitting.
    fn plus(self, record: &GenerationRecord) -> Result<Self, LedgerError> {
        Ok(Self {
            cost: GenerationCost::new(self.cost.amount() + record.cost.amount()).ok_or(LedgerError::Overflow)?,
            tokens: add_tokens(self.tokens, &record.tokens)?,
            requests: add_optional_counter(self.requests, Some(1))?,
            web_search_calls: (self.web_search_calls)
                .checked_add(record.billable_web_search_calls)
                .ok_or(LedgerError::Overflow)?,
        })
    }
}

fn add_record_to_model(
    model: &mut ModelAggregate,
    record: &GenerationRecord,
    sequence: Sequence,
) -> Result<(), LedgerError> {
    let spent = Spend::of_model(model).plus(record)?;
    model.cost = spent.cost;
    model.tokens = spent.tokens;
    model.request_count = spent.requests;
    model.billable_web_search_calls = spent.web_search_calls;
    model.first_sequence = model.first_sequence.min(sequence);
    Ok(())
}

fn add_tokens(running: UsageTokens, added: &GenerationTokens) -> Result<UsageTokens, LedgerError> {
    let sum = |first: u64, second: u64| first.checked_add(second).ok_or(LedgerError::Overflow);
    UsageTokens::new(
        sum(running.input(), added.input())?,
        sum(running.output(), added.output())?,
        sum(running.cache_read(), added.cache_read())?,
        sum(running.cache_write(), added.cache_write())?,
        add_optional_counter(running.reasoning(), added.reasoning())?,
    )
    .ok_or(LedgerError::Overflow)
}

/// Adds two counts either side may never have reported; anything unknown makes the sum unknown.
fn add_optional_counter(first: Option<u64>, second: Option<u64>) -> Result<Option<u64>, LedgerError> {
    match (first, second) {
        (Some(first), Some(second)) => first.checked_add(second).ok_or(LedgerError::Overflow).map(Some),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests;
