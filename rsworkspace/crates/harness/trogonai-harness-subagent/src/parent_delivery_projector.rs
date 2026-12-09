//! What a parent turn is shown of what its children have said.
//!
//! A parent does not poll its children. Once per turn boundary this walks the
//! parent's relationship index, asks each child it finds for the next thing
//! that child has to say, and renders whatever fits into one block of trusted
//! context. Nothing is written down as delivered until the turn that received
//! it says so, which is why [`Projector::prepare`] and
//! [`Projector::acknowledge`] are two calls and not one: a turn that dies
//! between them leaves every delivery exactly where it was.
//!
//! Two budgets keep one noisy child from starving the rest. The relationship
//! walk is a ring: it starts where the last turn stopped and writes down where
//! it got to, so a parent with more children than one turn can read rotates
//! through them across turns. Within one turn each child is offered a fair
//! share of what is left of the page rather than all of it, and a child whose
//! next delivery will not fit has the slot it sits in remembered so the next
//! turn starts there.
//!
//! Everything here answers with what it has rather than failing. A relationship
//! index that will not open, a child whose record refuses a read, a cursor that
//! could not be advanced: each is written to the trace and the walk carries on,
//! because a parent turn that refuses to start because one child is unreadable
//! is worse than a parent turn that has not heard from that child yet.

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::summary_index::RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::SessionId;

use crate::communication::{
    ConsumerId, MAX_DELIVERY_PAGE, PageLimit as DeliveryPageLimit, ParentAcknowledgement, ParentDeliveryPart,
    ParentDeliveryState, render_trusted_context,
};
use crate::communication_manager::{self, DeliveryRoute};
use crate::manager::as_session;
use crate::paging::PageLimit;
use crate::relationship_index::{IndexError, MAX_CANDIDATE_READS, MigrationStats, ScanLimit};

mod constants;

use constants::{PARENT_MODEL, PARENT_RELATIONSHIP_SCAN_LIMIT, PARENT_TURN_LIMIT, TRACE_SCOPE};

/// What the parent turn is called as a reader of its children's records.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "the reader name is a short constant with no NUL, inside the bound"
)]
pub fn consumer_id() -> ConsumerId {
    ConsumerId::new(PARENT_MODEL).expect("a reader name trogonai chose itself")
}

/// Where the relationship walk that found these deliveries began and ended.
///
/// One optional pair says the same thing and cannot be half filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiscoveryWindow {
    /// The slot the walk started at.
    pub start_offset: u64,
    /// The slot the next walk should start at.
    pub next_offset: u64,
}

/// One delivery a parent turn took in, and what saying so covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnAcknowledgement {
    /// The child whose record holds it.
    pub child_id: SessionId,
    /// The parent it was addressed to.
    pub target_session_id: SessionId,
    /// What acknowledging it says to that child's record.
    pub delivery: ParentAcknowledgement,
    /// The walk that found it, when one ran.
    pub discovery: Option<DiscoveryWindow>,
}

/// What one parent turn should take in, and what taking it in acknowledges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedTurn {
    /// The block of trusted context that goes in.
    pub content: String,
    /// What putting it in acknowledges.
    pub acknowledgements: Vec<TurnAcknowledgement>,
}

/// What one pass over a parent's children read.
///
/// These come back with the result instead, which is why they are public: a caller that wants
/// them no longer has to be inside this file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrepareCounters {
    /// How many session identifiers the discovery pass looked at.
    pub discovery_session_ids: usize,
    /// How many control records it read.
    pub discovery_control_reads: usize,
    /// How many of those turned out to be children of this parent.
    pub discovery_owned_ids: usize,
    /// How many children were asked for a page.
    pub child_pages: usize,
    /// How many deliveries those pages offered.
    pub delivery_candidates: usize,
    /// How many of them fit.
    pub accepted_deliveries: usize,
    /// How many times the block of trusted context was rendered.
    pub render_attempts: usize,
}

/// What one pass may spend.
///
/// The page limit carries its own bound, and the scan limit is only ever built here and in this
/// file's own tests.
#[derive(Debug, Clone, Copy)]
struct PrepareLimits {
    /// The most deliveries the turn takes in.
    turn: PageLimit,
    /// The most slots the relationship walk reads.
    relationship_scan: ScanLimit,
}

impl Default for PrepareLimits {
    fn default() -> Self {
        Self {
            turn: const {
                match PageLimit::new(PARENT_TURN_LIMIT) {
                    Ok(limit) => limit,
                    Err(_) => panic!("the delivery page bound is a page"),
                }
            },
            relationship_scan: const {
                match ScanLimit::new(PARENT_RELATIONSHIP_SCAN_LIMIT) {
                    Ok(limit) => limit,
                    Err(_) => panic!("what the migration pass leaves is a scan somebody may ask for"),
                }
            },
        }
    }
}

/// What a parent turn is shown of its children.
pub struct Projector<'sessions> {
    /// The sessions whose relationships and records this walks.
    relationships: &'sessions dyn crate::relationship_persistence::RelationshipPersistence,
    scheduler: &'sessions dyn crate::scheduler_persistence::SchedulerPersistence,
}

impl<'sessions> Projector<'sessions> {
    /// The projector over these sessions.
    #[must_use]
    pub const fn new(sessions: &'sessions SessionStore) -> Self {
        Self {
            relationships: sessions,
            scheduler: sessions,
        }
    }

    /// Build a projector from host-issued persistence over the same backend.
    #[must_use]
    pub const fn with_persistence(
        relationships: &'sessions dyn crate::relationship_persistence::RelationshipPersistence,
        scheduler: &'sessions dyn crate::scheduler_persistence::SchedulerPersistence,
    ) -> Self {
        Self {
            relationships,
            scheduler,
        }
    }

    /// What this parent's turn should take in next, or nothing when no child
    /// has anything to say that fits.
    pub async fn prepare(&self, host: &SessionHost<'_>, parent_id: &SessionId) -> Option<PreparedTurn> {
        self.prepare_counted(host, parent_id).await.0
    }

    /// The same pass, with what it spent.
    pub async fn prepare_counted(
        &self,
        host: &SessionHost<'_>,
        parent_id: &SessionId,
    ) -> (Option<PreparedTurn>, PrepareCounters) {
        self.prepare_with_limits(host, parent_id, PrepareLimits::default())
            .await
    }

    /// One pass over this parent's children, spending no more than `limits`.
    async fn prepare_with_limits(
        &self,
        host: &SessionHost<'_>,
        parent_id: &SessionId,
        limits: PrepareLimits,
    ) -> (Option<PreparedTurn>, PrepareCounters) {
        let mut counters = PrepareCounters::default();
        let index = self.relationships.relationships(parent_id);
        if let Err(error) = index.recover_for_query(host).await {
            trace_discovery_failure(host.tracer, parent_id, &error);
            return (None, counters);
        }
        let migration = match index.migrate_legacy_page(host).await {
            Ok(stats) => stats,
            Err(error) => {
                trace_migration_failure(host.tracer, parent_id, &error);
                MigrationStats::default()
            }
        };
        counters.discovery_session_ids += migration.candidate_reads;
        counters.discovery_control_reads += migration.candidate_reads;
        counters.discovery_owned_ids += migration.candidate_reads;

        let mut child_page = match index.delivery_page(limits.turn, limits.relationship_scan).await {
            Ok(page) => page,
            Err(error) => {
                if error == IndexError::InvalidIndex
                    && let Err(repair) = index.repair_for_query(host).await
                {
                    trace_discovery_failure(host.tracer, parent_id, &repair);
                }
                trace_discovery_failure(host.tracer, parent_id, &error);
                return (None, counters);
            }
        };
        counters.discovery_session_ids += child_page.slots_read;
        counters.discovery_owned_ids += child_page.candidates.len();
        child_page
            .candidates
            .sort_by(|left, right| left.child_id.cmp(&right.child_id));

        let manager = communication_manager::Manager::with_persistence(self.scheduler);
        let reader = consumer_id();
        let mut deliveries: Vec<ParentDeliveryPart> = Vec::new();
        let mut prepared_context: Option<String> = None;
        let mut deferred_offset: Option<u64> = None;
        let mut delivery_candidates: usize = 0;
        for (position, candidate) in child_page.candidates.iter().enumerate() {
            let remaining = limits.turn.get() - delivery_candidates;
            if remaining == 0 {
                for unprocessed in &child_page.candidates[position..] {
                    note_deferred_offset(
                        &mut deferred_offset,
                        unprocessed.slot,
                        child_page.start_offset,
                        child_page.high_watermark,
                    );
                }
                break;
            }
            counters.discovery_control_reads += 1;
            let later_candidates = child_page.candidates.len() - position - 1;
            let reserved = later_candidates.min(remaining - 1);
            #[expect(
                clippy::expect_used,
                reason = "remaining is at least one and at most the turn's page, and reserved leaves at least one of it"
            )]
            let child_limit =
                DeliveryPageLimit::new(remaining - reserved).expect("a share of a page is a page somebody may ask for");
            let owner = as_session(&candidate.child_id);
            let route = DeliveryRoute {
                owner_session_id: &owner,
                consumer_id: &reader,
                target_session_id: parent_id,
            };
            let page = match manager
                .prepare_parent_boundary_page(host, route, ParentDeliveryState::TurnBoundary, None, child_limit)
                .await
            {
                Ok(page) => page,
                Err(error) => {
                    trace_prepare_skip(host.tracer, &owner, parent_id, &error);
                    continue;
                }
            };
            delivery_candidates += page.deliveries.len();
            counters.child_pages += 1;
            counters.delivery_candidates += page.deliveries.len();
            for delivery in page.deliveries {
                deliveries.push(delivery);
                let Ok(updated) = render_trusted_context(&deliveries) else {
                    deliveries.pop();
                    note_deferred_offset(
                        &mut deferred_offset,
                        candidate.slot,
                        child_page.start_offset,
                        child_page.high_watermark,
                    );
                    break;
                };
                counters.accepted_deliveries += 1;
                counters.render_attempts += 1;
                prepared_context = Some(updated);
            }
        }

        let next_delivery_offset = deferred_offset.unwrap_or(child_page.next_offset);
        if deliveries.is_empty() {
            if let Err(error) = index
                .advance_delivery(child_page.start_offset, next_delivery_offset, host)
                .await
            {
                trace_discovery_advance_failure(host.tracer, parent_id, &error);
            }
            return (None, counters);
        }
        let Some(content) = prepared_context else {
            return (None, counters);
        };
        let window = DiscoveryWindow {
            start_offset: child_page.start_offset,
            next_offset: next_delivery_offset,
        };
        (
            Some(PreparedTurn {
                content,
                acknowledgements: build_acknowledgements(&deliveries, window),
            }),
            counters,
        )
    }

    /// Writes down that a parent turn took these in.
    ///
    /// Each is written to the child's own record. The relationship walk is
    /// written down only when every acknowledgement landed and every one of
    /// them names the same walk, because a walk half of whose deliveries were
    /// refused is a walk that has to happen again.
    pub async fn acknowledge(&self, host: &SessionHost<'_>, acknowledgements: &[TurnAcknowledgement]) {
        let manager = communication_manager::Manager::with_persistence(self.scheduler);
        let reader = consumer_id();
        let mut discovery: Option<(&SessionId, DiscoveryWindow)> = None;
        let mut all_acknowledged = true;
        for acknowledgement in acknowledgements {
            let route = DeliveryRoute {
                owner_session_id: &acknowledgement.child_id,
                consumer_id: &reader,
                target_session_id: &acknowledgement.target_session_id,
            };
            if let Err(error) = manager
                .acknowledge_parent_boundary(host, route, &acknowledgement.delivery)
                .await
            {
                all_acknowledged = false;
                trace_log!(
                    host.tracer,
                    TRACE_SCOPE,
                    "parent delivery acknowledgement failed child_id={} parent_id={} sequence={} outcome={}",
                    acknowledgement.child_id.as_str(),
                    acknowledgement.target_session_id.as_str(),
                    acknowledgement.delivery.sequence,
                    error.name()
                );
            }
            let Some(window) = acknowledgement.discovery else {
                all_acknowledged = false;
                continue;
            };
            match discovery {
                Some((parent_id, seen)) => {
                    if parent_id != &acknowledgement.target_session_id || seen != window {
                        all_acknowledged = false;
                    }
                }
                None => discovery = Some((&acknowledgement.target_session_id, window)),
            }
        }
        if all_acknowledged
            && let Some((parent_id, window)) = discovery
            && let Err(error) = self
                .relationships
                .relationships(parent_id)
                .advance_delivery(window.start_offset, window.next_offset, host)
                .await
        {
            trace_discovery_advance_failure(host.tracer, parent_id, &error);
        }
    }
}

/// What acknowledging each of these deliveries says.
fn build_acknowledgements(deliveries: &[ParentDeliveryPart], discovery: DiscoveryWindow) -> Vec<TurnAcknowledgement> {
    deliveries
        .iter()
        .map(|delivery| TurnAcknowledgement {
            child_id: delivery.source_id.clone(),
            target_session_id: delivery.target_id.clone(),
            delivery: delivery.acknowledgement(),
            discovery: Some(discovery),
        })
        .collect()
}

/// Keeps whichever of two slots the next walk would reach first.
fn note_deferred_offset(current: &mut Option<u64>, candidate: u64, start: u64, high_watermark: u64) {
    let Some(selected) = *current else {
        *current = Some(candidate);
        return;
    };
    if circular_slot_distance(candidate, start, high_watermark)
        < circular_slot_distance(selected, start, high_watermark)
    {
        *current = Some(candidate);
    }
}

/// How far past `start` a slot sits, counting the wrap.
const fn circular_slot_distance(slot: u64, start: u64, high_watermark: u64) -> u64 {
    if slot >= start {
        slot - start
    } else {
        high_watermark - start + slot
    }
}

/// Writes down that this parent's children could not be walked.
fn trace_discovery_failure(tracer: &Tracer, parent_id: &SessionId, error: &IndexError) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "parent delivery child discovery failed parent_id={} outcome={:?}",
        parent_id.as_str(),
        error
    );
}

/// Writes down that the pass filling this parent's index did not finish.
fn trace_migration_failure(tracer: &Tracer, parent_id: &SessionId, error: &IndexError) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "parent delivery relationship migration deferred parent_id={} outcome={:?}",
        parent_id.as_str(),
        error
    );
}

/// Writes down that where the walk got to was not written down.
fn trace_discovery_advance_failure(tracer: &Tracer, parent_id: &SessionId, error: &IndexError) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "parent delivery discovery cursor advance deferred parent_id={} outcome={:?}",
        parent_id.as_str(),
        error
    );
}

/// Writes down that one child was passed over this turn.
fn trace_prepare_skip(
    tracer: &Tracer,
    child_id: &SessionId,
    parent_id: &SessionId,
    error: &communication_manager::Error,
) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "parent delivery projection skipped child_id={} parent_id={} outcome={}",
        child_id.as_str(),
        parent_id.as_str(),
        error.name()
    );
}

impl std::fmt::Debug for Projector<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Projector").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
