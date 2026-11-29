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
//! Every path that loses track of something sets [`Availability::Incomplete`]
//! and records an incident, and nothing ever sets it back. The one transition
//! that recovers is [`Availability::Pending`] to [`Availability::Complete`],
//! which happens only when the last generation the runtime was waiting on has been
//! accounted for.

use std::cell::{RefCell, RefMut};
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::{Clock, Tracer, trace_log};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::tokens::Billing;
use trogonai_harness_types::{GenerationCost, GenerationId, GenerationRecord, GenerationTokens};

use crate::report::{
    self, BuildError, Completeness, Incident, IncidentKind, PendingMarker, SessionActivity, SessionModelSource,
    SessionSource, UsageTokens, build_session_snapshot, is_reportable,
};
use crate::session::publication::PublicationBatch;
use crate::session::usage::{
    Availability, GatewayOrigin, MAX_IDENTIFIER_BYTES, MAX_MODELS, MAX_PENDING_GENERATIONS, MAX_PUBLICATION_BACKLOG,
    ModelAggregate, PendingGeneration, Sequence, Snapshot, SnapshotError, TeamName, append_incident, validate,
};
use trogonai_harness_types::HttpStatus;

mod constants;
pub use constants::MAX_ACTIVE_INVOCATIONS;
use constants::TRACE_SCOPE;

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

/// Whoever can lend a session's ledger out, one borrow at a time.
///
/// Here both are futures on one task, so nothing reaches it at once; what remains is that a
/// worker owning no ledger has to reach the one its session keeps, wherever the session keeps
/// it. A borrow is lent for arithmetic and handed back before any await.
pub trait LedgerAccess {
    /// Lends the ledger out until the borrow is dropped.
    fn ledger(&self) -> RefMut<'_, Ledger>;
}

impl LedgerAccess for RefCell<Ledger> {
    fn ledger(&self) -> RefMut<'_, Ledger> {
        self.borrow_mut()
    }
}

/// A session's running account of what it has spent.
pub struct Ledger {
    clock: Arc<dyn Clock>,
    tracer: Tracer,
    billing: Availability,
    api_duration_complete: bool,
    wall_duration_complete: bool,
    code_complete: bool,
    next_sequence: Sequence,
    settled_through_sequence: u64,
    api_duration: Duration,
    wall_duration: Duration,
    active_started_at: Option<UnixMillis>,
    active: Vec<Sequence>,
    cost: GenerationCost,
    tokens: UsageTokens,
    request_count: Option<u64>,
    billable_web_search_calls: u64,
    lines_added: u64,
    lines_removed: u64,
    models: Vec<ModelAggregate>,
    pending: Vec<PendingGeneration>,
    publication_backlog: Vec<GenerationRecord>,
    incidents: Vec<Incident>,
    dirty: bool,
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ledger")
            .field("billing", &self.billing)
            .field("next_sequence", &self.next_sequence)
            .field("models", &self.models.len())
            .field("pending", &self.pending.len())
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
        Self {
            clock,
            tracer: Tracer::disabled(),
            billing: Availability::Complete,
            api_duration_complete: true,
            wall_duration_complete: true,
            code_complete: true,
            next_sequence: Sequence::FIRST,
            settled_through_sequence: 0,
            api_duration: Duration::ZERO,
            wall_duration: Duration::ZERO,
            active_started_at: None,
            active: Vec::new(),
            cost: GenerationCost::FREE,
            tokens: counted_tokens(0, 0, 0, 0, Some(0)),
            request_count: Some(0),
            billable_web_search_calls: 0,
            lines_added: 0,
            lines_removed: 0,
            models: Vec::new(),
            pending: Vec::new(),
            publication_backlog: Vec::new(),
            incidents: Vec::new(),
            dirty: false,
        }
    }

    /// A ledger for a session that predates usage accounting.
    ///
    /// Nothing is complete and nothing ever becomes complete: whatever this
    /// session spent before the runtime started counting is gone, and a report that
    /// showed a total would be showing the part the runtime happened to see.
    #[must_use]
    pub fn legacy(clock: Arc<dyn Clock>) -> Self {
        let mut ledger = Self::fresh(clock);
        ledger.billing = Availability::Legacy;
        ledger.api_duration_complete = false;
        ledger.wall_duration_complete = false;
        ledger.code_complete = false;
        ledger.tokens = counted_tokens(0, 0, 0, 0, None);
        ledger.request_count = None;
        ledger
    }

    /// The same ledger, recording what it loses track of.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Empties the ledger back to a fresh session's.
    pub fn reset_fresh(&mut self) {
        self.reset(true);
    }

    /// Empties the ledger back to a legacy session's.
    pub fn reset_legacy(&mut self) {
        self.reset(false);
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
        self.wall_duration_complete = true;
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
        let sequence = self.next_sequence;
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
        self.next_sequence = next;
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
        self.observe_generation(sequence, id, origin, team).inspect_err(|_| {
            self.billing = Availability::Incomplete;
            self.dirty = true;
        })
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
        let Some(pending_index) = self.pending.iter().position(|entry| entry.id == record.id) else {
            if settlement == Settlement::Published {
                self.remove_publication_backlog(&record.id);
            }
            return Ok(());
        };
        let pending_sequence = self.pending[pending_index].sequence;

        let model_index = self.models.iter().position(|model| model.model == record.model);
        if model_index.is_none() {
            if self.models.len() >= MAX_MODELS {
                return Err(self.lost_track());
            }
            if !self.model_name_fits(pending_index, record)? {
                return Err(self.lost_track());
            }
        }

        let next_cost = self.cost.amount() + record.cost.amount();
        let Some(next_cost) = GenerationCost::new(next_cost) else {
            return Err(self.fail_overflow());
        };
        let Ok(next_tokens) = add_tokens(self.tokens, &record.tokens) else {
            return Err(self.fail_overflow());
        };
        let next_request_count = match self.request_count {
            Some(requests) => match requests.checked_add(1) {
                Some(requests) => Some(requests),
                None => return Err(self.fail_overflow()),
            },
            None => None,
        };
        let Some(next_web_search_calls) = self
            .billable_web_search_calls
            .checked_add(record.billable_web_search_calls)
        else {
            return Err(self.fail_overflow());
        };

        match model_index {
            Some(index) => add_record_to_model(&mut self.models[index], record, pending_sequence)?,
            None => {
                let mut model = ModelAggregate {
                    model: record.model.clone(),
                    first_sequence: pending_sequence,
                    cost: GenerationCost::FREE,
                    tokens: counted_tokens(0, 0, 0, 0, Some(0)),
                    request_count: Some(0),
                    billable_web_search_calls: 0,
                };
                add_record_to_model(&mut model, record, pending_sequence)?;
                self.models.push(model);
            }
        }
        self.models.sort_by_key(|model| model.first_sequence);

        self.cost = next_cost;
        self.tokens = next_tokens;
        self.request_count = next_request_count;
        self.billable_web_search_calls = next_web_search_calls;

        self.pending.remove(pending_index);
        if settlement == Settlement::Published {
            self.remove_publication_backlog(&record.id);
        }
        if self.billing == Availability::Pending && self.pending.is_empty() {
            self.billing = Availability::Complete;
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
        let (Some(added), Some(removed)) = (
            self.lines_added.checked_add(additions),
            self.lines_removed.checked_add(deletions),
        ) else {
            self.code_complete = false;
            self.dirty = true;
            return Err(LedgerError::Overflow);
        };
        self.lines_added = added;
        self.lines_removed = removed;
        self.dirty = true;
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
        let elapsed = now.since(started).unwrap_or(Duration::ZERO);
        let (wall_duration, overflowed) = match self.wall_duration.checked_add(elapsed) {
            Some(total) => (total, false),
            None => (Duration::MAX, true),
        };
        Snapshot {
            billing: if self.active.is_empty() {
                self.billing
            } else {
                Availability::Incomplete
            },
            api_duration_complete: self.api_duration_complete && self.active.is_empty(),
            wall_duration_complete: self.wall_duration_complete && !overflowed,
            code_complete: self.code_complete,
            next_sequence: self.next_sequence,
            settled_through_sequence: self.settled_through_sequence,
            api_duration: self.api_duration,
            wall_duration,
            cost: self.cost,
            tokens: self.tokens,
            request_count: self.request_count,
            billable_web_search_calls: self.billable_web_search_calls,
            lines_added: self.lines_added,
            lines_removed: self.lines_removed,
            models: self.models.clone(),
            pending: self.pending.clone(),
            publication_backlog: self.publication_backlog.clone(),
            incidents: self.incidents.clone(),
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
            completeness: completeness_of(taken.billing),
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

        self.billing = source.billing;
        self.api_duration_complete = source.api_duration_complete;
        self.wall_duration_complete = source.wall_duration_complete;
        self.code_complete = source.code_complete;
        self.next_sequence = source.next_sequence;
        self.settled_through_sequence = source.settled_through_sequence;
        self.api_duration = source.api_duration;
        self.wall_duration = Duration::ZERO;
        match session_started_at {
            Some(started) if started.as_millis() > 0 && started <= now => {
                self.active_started_at = Some(started);
            }
            _ => {
                self.wall_duration_complete = false;
                self.active_started_at = Some(now);
            }
        }
        self.active.clear();
        self.cost = source.cost;
        self.tokens = source.tokens;
        self.request_count = source.request_count;
        self.billable_web_search_calls = source.billable_web_search_calls;
        self.lines_added = source.lines_added;
        self.lines_removed = source.lines_removed;
        self.models = source.models.clone();
        self.pending = source.pending.clone();
        self.publication_backlog = source.publication_backlog.clone();
        self.incidents = source.incidents.clone();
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
        if self.matches(persisted) {
            self.dirty = false;
        }
    }

    /// Says an edit's line counts were never seen.
    pub fn mark_code_incomplete(&mut self) {
        self.code_complete = false;
        self.dirty = true;
    }

    /// Says something was billed that the ledger will never account for.
    pub fn mark_billing_incomplete(&mut self) {
        self.billing = Availability::Incomplete;
        let occurred_at = UnixMillis::new(self.now().as_millis().max(0));
        self.record_incident(IncidentKind::Incomplete, occurred_at);
        self.dirty = true;
    }

    /// Gives up on a generation whose account can never be recovered.
    ///
    /// The moment recorded is when the runtime first saw the generation, not now, so a
    /// report of the window it belonged to is the one that shows the gap.
    pub fn reject_pending_generation(&mut self, id: &GenerationId) {
        if let Some(index) = self.pending.iter().position(|entry| &entry.id == id) {
            let removed = self.pending.remove(index);
            let occurred_at = removed.observed_at.unwrap_or_else(|| self.now());
            self.record_incident(IncidentKind::Incomplete, occurred_at);
        }
        self.billing = Availability::Incomplete;
        self.dirty = true;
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
        if !self.pending.iter().any(|entry| entry.id == record.id) {
            return Ok(());
        }
        if let Some(staged) = self.publication_backlog.iter().find(|staged| staged.id == record.id) {
            if staged == record {
                return Ok(());
            }
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage profile publication conflicts id={}",
                record.id.as_str()
            );
            self.record_incident(IncidentKind::Incomplete, created_at(record));
            return Err(self.conflicting_identity());
        }
        if self.publication_backlog.len() == MAX_PUBLICATION_BACKLOG {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage profile publication backlog full id={}",
                record.id.as_str()
            );
            self.record_incident(IncidentKind::Incomplete, created_at(record));
            return Err(self.lost_track());
        }
        self.publication_backlog.push(record.clone());
        self.dirty = true;
        Ok(())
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
        for entry in &mut self.pending {
            if entry.observed_at.is_none() {
                entry.observed_at = Some(observed_at);
                self.dirty = true;
                checkpoint_changed = true;
            }
        }

        PublicationBatch {
            pending: self
                .pending
                .iter()
                .map(|entry| PendingMarker {
                    id: entry.id.clone(),
                    observed_at: entry.observed_at.unwrap_or(observed_at),
                })
                .collect(),
            incidents: self.incidents.clone(),
            facts: self.publication_backlog.clone(),
            checkpoint_changed,
        }
    }

    /// Gives up on a fact the profile ledger took but the totals could not.
    ///
    /// The cost is lost either way, so the backlog copy goes too: keeping it
    /// would republish a fact the profile already holds on every later flush,
    /// and the ledger has already stopped claiming a total it can stand behind.
    pub fn abandon_publication(&mut self, record: &GenerationRecord) {
        self.billing = Availability::Incomplete;
        self.record_incident(IncidentKind::Incomplete, created_at(record));
        self.remove_publication_backlog(&record.id);
        self.dirty = true;
    }

    /// Drops the staged fact for one generation, if there is one.
    pub fn remove_publication_backlog(&mut self, id: &GenerationId) {
        if let Some(index) = self.publication_backlog.iter().position(|staged| &staged.id == id) {
            self.publication_backlog.remove(index);
            self.dirty = true;
        }
    }

    /// Drops one incident the profile ledger has taken over holding.
    ///
    /// An incident is a moment, not a count, so the first entry that names the
    /// same moment and the same loss is the one removed: two of them would be
    /// the same fact written twice.
    pub fn remove_incident(&mut self, incident: Incident) {
        if let Some(index) = self.incidents.iter().position(|existing| *existing == incident) {
            self.incidents.remove(index);
            self.dirty = true;
        }
    }

    /// The facts the profile ledger has not accepted yet.
    #[must_use]
    pub fn publication_backlog(&self) -> &[GenerationRecord] {
        &self.publication_backlog
    }

    /// The generations still waiting to be accounted for.
    #[must_use]
    pub fn pending(&self) -> &[PendingGeneration] {
        &self.pending
    }

    /// How much of its own account the ledger can vouch for right now.
    #[must_use]
    pub const fn billing(&self) -> Availability {
        self.billing
    }

    /// Takes an invocation number back, and says whether it was one in flight.
    ///
    /// A number that was never handed out, or was handed back already, means the
    /// ledger's account of what is in flight is wrong; the first case is loud
    /// because it also means the durations are short, and the second is silent
    /// because the first hand-back already did the accounting.
    fn settle(&mut self, sequence: Sequence, duration: Duration, outcome: DeliveryOutcome) -> bool {
        if sequence >= self.next_sequence {
            self.billing = Availability::Incomplete;
            self.api_duration_complete = false;
            self.dirty = true;
            return false;
        }
        let Some(index) = self.active.iter().position(|active| *active == sequence) else {
            return false;
        };
        self.active.swap_remove(index);
        let Some(api_duration) = self.api_duration.checked_add(duration) else {
            self.billing = Availability::Incomplete;
            self.api_duration_complete = false;
            self.dirty = true;
            return false;
        };
        self.api_duration = api_duration;
        match outcome {
            DeliveryOutcome::Unbilled | DeliveryOutcome::ObservedGeneration => {}
            DeliveryOutcome::PossiblyBilledWithoutIdentity | DeliveryOutcome::AmbiguousDelivery => {
                self.billing = Availability::Incomplete;
                let occurred_at = self.now();
                self.record_incident(IncidentKind::Incomplete, occurred_at);
            }
        }
        if self.active.is_empty() {
            self.settled_through_sequence = self.next_sequence.get() - 1;
        }
        self.dirty = true;
        true
    }

    /// Writes down a generation the ledger will have to ask about later.
    fn observe_generation(
        &mut self,
        sequence: Sequence,
        id: &GenerationId,
        origin: &GatewayOrigin,
        team: Option<&TeamName>,
    ) -> Result<(), LedgerError> {
        for entry in &self.pending {
            if entry.sequence == sequence && &entry.id != id {
                return Err(self.conflicting_identity());
            }
            if &entry.id == id {
                if entry.sequence != sequence || &entry.origin != origin || entry.team.as_ref() != team {
                    return Err(self.conflicting_identity());
                }
                return Ok(());
            }
        }
        if self.pending.len() >= MAX_PENDING_GENERATIONS {
            return Err(self.lost_track());
        }

        let mut added = id.as_str().len() + origin.as_str().len();
        if let Some(team) = team {
            added += team.as_str().len();
        }
        let Some(next_identifier_bytes) = self.identifier_bytes().checked_add(added) else {
            return Err(self.fail_overflow());
        };
        if next_identifier_bytes > MAX_IDENTIFIER_BYTES {
            return Err(self.lost_track());
        }

        let observed_at = self.now();
        self.pending.push(PendingGeneration {
            id: id.clone(),
            sequence,
            origin: origin.clone(),
            team: team.cloned(),
            observed_at: Some(observed_at),
        });
        if self.billing == Availability::Complete {
            self.billing = Availability::Pending;
        }
        self.dirty = true;
        Ok(())
    }

    /// Whether a new model row would fit inside the identifier budget.
    ///
    /// The generation that is settling releases its own identifiers as it goes,
    /// so the budget is measured after that release rather than before it.
    fn model_name_fits(&mut self, pending_index: usize, record: &GenerationRecord) -> Result<bool, LedgerError> {
        let resolved = &self.pending[pending_index];
        let mut released = resolved
            .id
            .as_str()
            .len()
            .saturating_add(resolved.origin.as_str().len());
        if let Some(team) = &resolved.team {
            released = released.saturating_add(team.as_str().len());
        }
        let Some(next) = self
            .identifier_bytes()
            .saturating_sub(released)
            .checked_add(record.model.as_str().len())
        else {
            return Err(self.fail_overflow());
        };
        Ok(next <= MAX_IDENTIFIER_BYTES)
    }

    /// Every byte of identifier the ledger is holding on to.
    fn identifier_bytes(&self) -> usize {
        let mut total: usize = 0;
        for model in &self.models {
            total = total.saturating_add(model.model.as_str().len());
        }
        for generation in &self.pending {
            total = total.saturating_add(generation.id.as_str().len());
            total = total.saturating_add(generation.origin.as_str().len());
            if let Some(team) = &generation.team {
                total = total.saturating_add(team.as_str().len());
            }
        }
        for record in &self.publication_backlog {
            total = total.saturating_add(record.id.as_str().len());
            total = total.saturating_add(record.model.as_str().len());
        }
        total
    }

    /// Writes down a moment the ledger lost part of its account.
    ///
    /// The list is bounded, and a list that fills up collapses to one incident
    /// at the latest moment anything went wrong. That is deliberately lossy in
    /// the direction of over-reporting: a report that sees one incident at the
    /// newest moment covers every window the sixteen it replaced fell in.
    fn record_incident(&mut self, kind: IncidentKind, occurred_at: UnixMillis) {
        let _ = append_incident(&mut self.incidents, Incident { occurred_at, kind });
    }

    /// Whether the ledger holds exactly what this record says it does.
    fn matches(&self, persisted: &Snapshot) -> bool {
        self.active.is_empty()
            && self.billing == persisted.billing
            && self.api_duration_complete == persisted.api_duration_complete
            && self.wall_duration_complete == persisted.wall_duration_complete
            && self.code_complete == persisted.code_complete
            && self.next_sequence == persisted.next_sequence
            && self.settled_through_sequence == persisted.settled_through_sequence
            && self.api_duration == persisted.api_duration
            && self.cost == persisted.cost
            && self.tokens == persisted.tokens
            && self.request_count == persisted.request_count
            && self.billable_web_search_calls == persisted.billable_web_search_calls
            && self.lines_added == persisted.lines_added
            && self.lines_removed == persisted.lines_removed
            && self.models == persisted.models
            && self.pending == persisted.pending
            && self.publication_backlog == persisted.publication_backlog
            && self.incidents == persisted.incidents
    }

    /// Empties the ledger, keeping the clock and the tracer it was built with.
    fn reset(&mut self, fresh: bool) {
        if !self.pending.is_empty() || !self.active.is_empty() {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage reset drops live state pending={} active={}",
                self.pending.len(),
                self.active.len()
            );
        }
        let now = self.now();
        self.billing = if fresh {
            Availability::Complete
        } else {
            Availability::Legacy
        };
        self.api_duration_complete = fresh;
        self.wall_duration_complete = fresh;
        self.code_complete = fresh;
        self.next_sequence = Sequence::FIRST;
        self.settled_through_sequence = 0;
        self.api_duration = Duration::ZERO;
        self.wall_duration = Duration::ZERO;
        self.active_started_at = Some(now);
        self.active.clear();
        self.cost = GenerationCost::FREE;
        self.tokens = counted_tokens(0, 0, 0, 0, fresh.then_some(0));
        self.request_count = fresh.then_some(0);
        self.billable_web_search_calls = 0;
        self.lines_added = 0;
        self.lines_removed = 0;
        self.models.clear();
        self.pending.clear();
        self.publication_backlog.clear();
        self.incidents.clear();
        self.dirty = false;
    }

    /// Says the ledger can no longer vouch for itself, and why the caller cares.
    fn lost_track(&mut self) -> LedgerError {
        self.billing = Availability::Incomplete;
        self.dirty = true;
        LedgerError::CapacityExceeded
    }

    /// The same, for a total that stopped fitting.
    fn fail_overflow(&mut self) -> LedgerError {
        self.billing = Availability::Incomplete;
        self.dirty = true;
        LedgerError::Overflow
    }

    /// The same, for two accounts of one generation that disagree.
    fn conflicting_identity(&mut self) -> LedgerError {
        self.billing = Availability::Incomplete;
        self.dirty = true;
        LedgerError::ConflictingIdentity
    }

    /// The moment the host's clock says it is, never before the epoch.
    fn now(&self) -> UnixMillis {
        UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0))
    }
}

/// Where a generation's fact stands with the profile ledger as it settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settlement {
    /// The profile ledger has not taken the fact, so nothing is staged for it.
    Unpublished,
    /// The profile ledger has taken the fact, so the backlog copy is spent.
    Published,
}

/// When the gateway says a generation happened, as the ledger keeps moments.
fn created_at(record: &GenerationRecord) -> UnixMillis {
    UnixMillis::new(record.created_at.as_millis())
}

/// The record a stream's own billing block describes.
///
/// The gateway reports the input total with its cache halves folded in, so the
/// uncached prompt is recovered the same way the record parser recovers it.
/// Counts that cannot be taken apart that way are counts that contradict
/// themselves, and they are refused rather than added to a total whose field
/// names would then be wrong.
fn billed_record(id: &GenerationId, billing: &Billing) -> Result<GenerationRecord, LedgerError> {
    let prompt = billing
        .input_tokens
        .checked_sub(billing.cache_read_tokens)
        .and_then(|uncached| uncached.checked_sub(billing.cache_write_tokens))
        .ok_or(LedgerError::InvalidRecord)?;
    let completion = billing
        .output_tokens
        .checked_sub(billing.reasoning_tokens.unwrap_or(0))
        .ok_or(LedgerError::InvalidRecord)?;
    Ok(GenerationRecord {
        id: id.clone(),
        created_at: billing.created_at,
        model: billing.model.clone(),
        cost: GenerationCost::new(billing.total_cost).ok_or(LedgerError::InvalidRecord)?,
        tokens: GenerationTokens::new(
            prompt,
            completion,
            billing.cache_read_tokens,
            billing.cache_write_tokens,
            billing.reasoning_tokens,
        )
        .ok_or(LedgerError::InvalidRecord)?,
        billable_web_search_calls: billing.billable_web_search_calls,
    })
}

/// One gateway request, from the number it was given to what it turned out to cost.
///
/// Here a caller with no ledger simply does not begin an observation, so both the null pointer
/// and the sentinel are gone and every observation in existence names a real invocation.
#[derive(Debug)]
pub struct GatewayObservation {
    sequence: Sequence,
    started_at: UnixMillis,
}

impl GatewayObservation {
    /// Numbers the request that is about to go out.
    ///
    /// # Errors
    ///
    /// [`LedgerError`] when the ledger has no number to give.
    pub fn begin(ledger: &mut Ledger) -> Result<Self, LedgerError> {
        Ok(Self {
            sequence: ledger.reserve_invocation()?,
            started_at: ledger.now(),
        })
    }

    /// Hands the number back for a request that never produced a response.
    ///
    /// The caller supplies the outcome because only the transport knows whether
    /// the bytes reached the gateway before it gave up.
    pub fn fail(self, ledger: &mut Ledger, outcome: DeliveryOutcome) {
        let elapsed = self.elapsed(ledger);
        ledger.finish_invocation(self.sequence, elapsed, outcome);
    }

    /// Hands the number back for a request that produced a response.
    ///
    /// Four things can be true of a finished request, and they are checked in
    /// the order that costs the runtime the least confidence to be wrong about. A
    /// transport that cannot say whether the request was delivered outranks
    /// everything, because a generation may have been billed under an identity
    /// The runtime will never see. A non-200 is the only case that proves nothing was
    /// billed. In between, a 200 with a usable identity is the good case, and a
    /// 200 without one means something was almost certainly billed that the
    /// ledger cannot name.
    ///
    /// Billing that arrived on the stream is a shortcut, not the authority, so
    /// an account it cannot take is logged and left for reconciliation to fetch
    /// again rather than failing the turn.
    ///
    /// # Errors
    ///
    /// [`LedgerError`] when the generation itself could not be written down. The
    /// invocation is handed back either way.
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

    /// How long the request took, never less than nothing.
    fn elapsed(&self, ledger: &Ledger) -> Duration {
        ledger.now().since(self.started_at).unwrap_or(Duration::ZERO)
    }
}

/// Adds one generation's account into a model's row.
///
/// All of it or none of it: a row that took the tokens and then failed on the
/// cost would leave the ledger's two accounts of itself disagreeing, which is
/// exactly what [`crate::session::usage::validate`] refuses to load.
fn add_record_to_model(
    model: &mut ModelAggregate,
    record: &GenerationRecord,
    sequence: Sequence,
) -> Result<(), LedgerError> {
    let cost = GenerationCost::new(model.cost.amount() + record.cost.amount()).ok_or(LedgerError::Overflow)?;
    let tokens = add_tokens(model.tokens, &record.tokens)?;
    let request_count = match model.request_count {
        Some(requests) => Some(requests.checked_add(1).ok_or(LedgerError::Overflow)?),
        None => None,
    };
    let billable_web_search_calls = model
        .billable_web_search_calls
        .checked_add(record.billable_web_search_calls)
        .ok_or(LedgerError::Overflow)?;

    model.cost = cost;
    model.tokens = tokens;
    model.request_count = request_count;
    model.billable_web_search_calls = billable_web_search_calls;
    model.first_sequence = model.first_sequence.min(sequence);
    Ok(())
}

/// Adds a generation's counts into a running total.
fn add_tokens(running: UsageTokens, added: &GenerationTokens) -> Result<UsageTokens, LedgerError> {
    let reasoning = add_optional_counter(running.reasoning(), added.reasoning())?;
    let input = running
        .input()
        .checked_add(added.input())
        .ok_or(LedgerError::Overflow)?;
    let output = running
        .output()
        .checked_add(added.output())
        .ok_or(LedgerError::Overflow)?;
    let cache_read = running
        .cache_read()
        .checked_add(added.cache_read())
        .ok_or(LedgerError::Overflow)?;
    let cache_write = running
        .cache_write()
        .checked_add(added.cache_write())
        .ok_or(LedgerError::Overflow)?;
    UsageTokens::new(input, output, cache_read, cache_write, reasoning).ok_or(LedgerError::Overflow)
}

/// Adds two counts either side may never have reported.
///
/// Unknown plus anything is unknown, which is the point: one gateway that never
/// mentioned reasoning tokens makes the session's reasoning total a thing the runtime
/// does not know, rather than a number that reads as a fact.
fn add_optional_counter(first: Option<u64>, second: Option<u64>) -> Result<Option<u64>, LedgerError> {
    match (first, second) {
        (Some(first), Some(second)) => first.checked_add(second).ok_or(LedgerError::Overflow).map(Some),
        _ => Ok(None),
    }
}

/// A set of counts that is known to hold together.
fn counted_tokens(input: u64, output: u64, cache_read: u64, cache_write: u64, reasoning: Option<u64>) -> UsageTokens {
    UsageTokens::new(input, output, cache_read, cache_write, reasoning)
        .expect("counts that were checked when they were built still hold together")
}

/// What the shared report calls the same four answers.
const fn completeness_of(billing: Availability) -> Completeness {
    match billing {
        Availability::Complete => Completeness::Complete,
        Availability::Pending => Completeness::Pending,
        Availability::Incomplete => Completeness::Incomplete,
        Availability::Legacy => Completeness::Legacy,
    }
}

#[cfg(test)]
mod tests;
