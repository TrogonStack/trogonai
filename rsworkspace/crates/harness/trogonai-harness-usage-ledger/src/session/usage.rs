//! What a session writes down about what it has spent, and how it is checked.
//!
//! A [`Snapshot`] is redundant on purpose: it carries both the per-model rows
//! and the totals they add up to. [`validate`] is what makes the redundancy
//! worth having, because a file that has been edited, truncated, or written by
//! something that got the arithmetic wrong stops being a ledger the moment its
//! own two accounts of itself disagree.

pub use crate::session::constants::MAX_SNAPSHOT_BYTES;
use crate::session::constants::{
    MAX_IDENTIFIER_BYTES, MAX_MODELS, MAX_ORIGIN_BYTES, MAX_PENDING_GENERATIONS, MAX_PUBLICATION_BACKLOG,
    MAX_TEAM_BYTES, MAX_USAGE_INCIDENTS, RICH_FIELDS, ROLLBACK_FIELDS,
};
use std::fmt::{Display, Write as _};
use std::num::NonZeroU64;
use std::time::Duration;

use serde_json::{Map, Value};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{GenerationCost, GenerationId, GenerationRecord, ModelId};

use crate::WRITE_CANNOT_FAIL;
use crate::generation::record_codec::{self, push_json_string};
use crate::report::{Completeness, Incident, IncidentKind, UsageTokens, is_reportable, is_reportable_model};

/// A Gateway invocation's place in a session's order.
///
/// Counting from one is the whole of the invariant, so it lives in the type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sequence(NonZeroU64);

impl Sequence {
    /// The first invocation a session makes.
    pub const FIRST: Self = Self(NonZeroU64::MIN);

    /// Wraps a count that starts at one.
    #[must_use]
    pub const fn new(number: u64) -> Option<Self> {
        match NonZeroU64::new(number) {
            Some(number) => Some(Self(number)),
            None => None,
        }
    }

    /// The count.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// The gateway a generation was billed through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayOrigin(String);

impl GatewayOrigin {
    /// Wraps an origin a snapshot may name.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Option<Self> {
        bounded_label(raw.into(), MAX_ORIGIN_BYTES).map(Self)
    }

    /// Borrows the text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The team a generation was billed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamName(String);

impl TeamName {
    /// Wraps a team a snapshot may name.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Option<Self> {
        bounded_label(raw.into(), MAX_TEAM_BYTES).map(Self)
    }

    /// Borrows the text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Non-empty printable ASCII with no spaces, no longer than `max`: what may go on a terminal
/// unescaped and cannot be read as two words.
fn bounded_label(raw: String, max: usize) -> Option<String> {
    (!raw.is_empty() && raw.len() <= max && raw.bytes().all(|byte| (0x21..=0x7e).contains(&byte))).then_some(raw)
}

/// Everything one model accounts for in a session.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelAggregate {
    /// Which model.
    pub model: ModelId,
    /// The earliest invocation it served, which is what orders the rows.
    pub first_sequence: Sequence,
    /// What it cost.
    pub cost: GenerationCost,
    /// What it spent.
    pub tokens: UsageTokens,
    /// How many requests went to it, when the runtime counted them.
    pub request_count: Option<u64>,
    /// How many web searches were billed through it.
    pub billable_web_search_calls: u64,
}

/// A generation whose identity the runtime knows and whose account it does not yet have.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingGeneration {
    /// Which generation.
    pub id: GenerationId,
    /// The invocation that produced it.
    pub sequence: Sequence,
    /// Where to ask about it.
    pub origin: GatewayOrigin,
    /// Whose account it is billed to, when a team owns it.
    pub team: Option<TeamName>,
    /// When the runtime first saw it, in the rich shape only.
    pub observed_at: Option<UnixMillis>,
}

/// A session's whole ledger, as it is written down.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// How much of this runtime can vouch for.
    pub billing: Completeness,
    /// Whether every invocation's duration was measured.
    pub api_duration_complete: bool,
    /// Whether the wall clock covers the whole session.
    pub wall_duration_complete: bool,
    /// Whether every edit's line counts were seen.
    pub code_complete: bool,
    /// The invocation number the next reservation will take.
    pub next_sequence: Sequence,
    /// The highest invocation whose outcome is settled; zero when none is.
    pub settled_through_sequence: u64,
    /// Time spent waiting on the gateway.
    pub api_duration: Duration,
    /// Time the session has been open.
    pub wall_duration: Duration,
    /// What the session cost, which the rows must add up to.
    pub cost: GenerationCost,
    /// What the session spent, which the rows must add up to.
    pub tokens: UsageTokens,
    /// How many requests the session made, when the runtime counted them.
    pub request_count: Option<u64>,
    /// How many web searches were billed to it.
    pub billable_web_search_calls: u64,
    /// Lines the session added to the workspace.
    pub lines_added: u64,
    /// Lines the session removed from it.
    pub lines_removed: u64,
    /// One row per model, ordered by the first invocation each served.
    pub models: Vec<ModelAggregate>,
    /// Generations still waiting to be reconciled.
    pub pending: Vec<PendingGeneration>,
    /// Accounts settled here but not yet published to the profile ledger.
    pub publication_backlog: Vec<GenerationRecord>,
    /// What went wrong, so a later report can say so rather than under-report.
    pub incidents: Vec<Incident>,
}

impl Snapshot {
    /// A fresh session's ledger: nothing spent, and everything complete because nothing yet could
    /// be missing.
    #[must_use]
    pub const fn fresh() -> Self {
        Self::blank(Completeness::Complete, true)
    }

    /// A ledger for a session that predates usage accounting.
    #[must_use]
    pub const fn legacy() -> Self {
        Self::blank(Completeness::Legacy, false)
    }

    /// A ledger that has spent nothing it can vouch for.
    #[must_use]
    pub const fn incomplete() -> Self {
        Self::blank(Completeness::Incomplete, false)
    }

    const fn blank(billing: Completeness, counted: bool) -> Self {
        Self {
            billing,
            api_duration_complete: counted,
            wall_duration_complete: counted,
            code_complete: counted,
            next_sequence: Sequence::FIRST,
            settled_through_sequence: 0,
            api_duration: Duration::ZERO,
            wall_duration: Duration::ZERO,
            cost: GenerationCost::FREE,
            tokens: if counted {
                UsageTokens::COUNTED_ZERO
            } else {
                UsageTokens::ZERO
            },
            request_count: if counted { Some(0) } else { None },
            billable_web_search_calls: 0,
            lines_added: 0,
            lines_removed: 0,
            models: Vec::new(),
            pending: Vec::new(),
            publication_backlog: Vec::new(),
            incidents: Vec::new(),
        }
    }
}

/// Why a snapshot is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotError {
    /// The ledger contradicts itself, or what was read is not a ledger.
    #[error("what was stored is not a usage snapshot")]
    Malformed,
    /// The ledger holds more than a ledger is allowed to hold.
    #[error("a usage snapshot holds more than it may")]
    CapacityExceeded,
}

/// Which of the two frozen shapes a snapshot is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// The shape older binaries can read. Nothing may be added to it: a binary that predates a
    /// field rejects a snapshot carrying it rather than ignoring it.
    Rollback,
    /// The current shape, which carries everything the runtime records.
    Rich,
}

/// Writes down a moment a ledger lost part of its account.
///
/// The list is bounded, and a list that fills up collapses to one incident at the latest moment
/// anything went wrong: deliberately lossy in the direction of over-reporting, because a report
/// that sees one incident at the newest moment covers every window the sixteen it replaced fell
/// in.
///
/// # Errors
///
/// [`SnapshotError::Malformed`] for a moment before the epoch.
pub fn append_incident(incidents: &mut Vec<Incident>, incident: Incident) -> Result<(), SnapshotError> {
    if !incident.is_valid() {
        return Err(SnapshotError::Malformed);
    }
    if incidents.contains(&incident) {
        return Ok(());
    }
    if incidents.len() >= MAX_USAGE_INCIDENTS {
        let newest = incidents
            .iter()
            .map(|existing| existing.occurred_at)
            .fold(incident.occurred_at, UnixMillis::max);
        incidents.clear();
        incidents.push(Incident {
            occurred_at: newest,
            kind: IncidentKind::Incomplete,
        });
        return Ok(());
    }
    incidents.push(incident);
    Ok(())
}

/// Whether a stored session can still owe the profile ledger something.
///
/// Answering yes when the answer is no costs a recovery pass. Answering no when
/// the answer is yes loses usage nobody will ever account for again, so every
/// reason to be unsure counts as a yes.
#[must_use]
pub fn needs_profile_recovery(snapshot: &Snapshot) -> bool {
    snapshot.settled_through_sequence != snapshot.next_sequence.get() - 1
        || !snapshot.pending.is_empty()
        || !snapshot.publication_backlog.is_empty()
        || !snapshot.incidents.is_empty()
}

/// Whether a snapshot's two accounts of itself agree.
///
/// # Errors
///
/// [`SnapshotError::CapacityExceeded`] when there are more rows, or more bytes
/// of identifier, than a ledger may hold, and [`SnapshotError::Malformed`] when
/// the rows and the totals disagree or a row says something impossible.
pub fn validate(snapshot: &Snapshot) -> Result<(), SnapshotError> {
    if !validate_contract(snapshot, false)? {
        return Err(SnapshotError::Malformed);
    }
    Ok(())
}

/// Checks the contract, answering whether the per-model cache counts fit their inputs.
///
/// Only `allow_legacy_cache` lets a row whose cache counts do not fit through, as `false`.
fn validate_contract(snapshot: &Snapshot, allow_legacy_cache: bool) -> Result<bool, SnapshotError> {
    let next = snapshot.next_sequence.get();
    if snapshot.settled_through_sequence >= next {
        return Err(SnapshotError::Malformed);
    }
    if snapshot.models.len() > MAX_MODELS
        || snapshot.pending.len() > MAX_PENDING_GENERATIONS
        || snapshot.publication_backlog.len() > MAX_PUBLICATION_BACKLOG
        || snapshot.incidents.len() > MAX_USAGE_INCIDENTS
    {
        return Err(SnapshotError::CapacityExceeded);
    }
    if matches!(
        (snapshot.billing, snapshot.pending.is_empty()),
        (Completeness::Complete, false) | (Completeness::Pending, true)
    ) {
        return Err(SnapshotError::Malformed);
    }

    let mut identifier_bytes: usize = 0;
    let mut widen = |added: usize| -> Result<(), SnapshotError> {
        identifier_bytes = identifier_bytes
            .checked_add(added)
            .ok_or(SnapshotError::CapacityExceeded)?;
        Ok(())
    };
    let mut totals = Sums::new(snapshot);
    let mut cache_totals_valid = true;
    for (index, model) in snapshot.models.iter().enumerate() {
        if !is_reportable_model(&model.model) || model.first_sequence.get() >= next {
            return Err(SnapshotError::Malformed);
        }
        if model.tokens.cache_read() > model.tokens.input() || model.tokens.cache_write() > model.tokens.input() {
            if !allow_legacy_cache {
                return Err(SnapshotError::Malformed);
            }
            cache_totals_valid = false;
        }
        if model
            .tokens
            .reasoning()
            .is_some_and(|reasoning| reasoning > model.tokens.output())
        {
            return Err(SnapshotError::Malformed);
        }
        widen(model.model.as_str().len())?;
        totals.add_model(model)?;
        let earlier = &snapshot.models[..index];
        if earlier.iter().any(|prior| prior.model == model.model)
            || earlier
                .last()
                .is_some_and(|prior| prior.first_sequence >= model.first_sequence)
        {
            return Err(SnapshotError::Malformed);
        }
    }
    totals.agrees_with(snapshot)?;

    for (index, generation) in snapshot.pending.iter().enumerate() {
        if generation.sequence.get() >= next
            || generation
                .observed_at
                .is_some_and(|observed_at| observed_at.as_millis() < 0)
        {
            return Err(SnapshotError::Malformed);
        }
        widen(generation.id.as_str().len())?;
        widen(generation.origin.as_str().len())?;
        if let Some(team) = &generation.team {
            widen(team.as_str().len())?;
        }
        if snapshot.pending[..index]
            .iter()
            .any(|prior| prior.id == generation.id || prior.sequence == generation.sequence)
        {
            return Err(SnapshotError::Malformed);
        }
    }

    for (index, record) in snapshot.publication_backlog.iter().enumerate() {
        if !is_reportable(record) {
            return Err(SnapshotError::Malformed);
        }
        widen(record.id.as_str().len())?;
        widen(record.model.as_str().len())?;
        if snapshot.publication_backlog[..index]
            .iter()
            .any(|prior| prior.id == record.id)
        {
            return Err(SnapshotError::Malformed);
        }
    }

    if !snapshot.incidents.iter().all(Incident::is_valid) {
        return Err(SnapshotError::Malformed);
    }
    if identifier_bytes > MAX_IDENTIFIER_BYTES {
        return Err(SnapshotError::CapacityExceeded);
    }
    Ok(cache_totals_valid)
}

/// The totals the rows add up to, kept beside the totals the snapshot claims.
struct Sums {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: Option<u64>,
    request_count: Option<u64>,
    billable_web_search_calls: u64,
    cost: f64,
}

impl Sums {
    /// Starts from what the snapshot claims to know.
    ///
    /// A snapshot that says nothing about reasoning is not contradicted by rows
    /// that say nothing either, so the accumulator starts unknown and stays
    /// unknown. A snapshot that does count reasoning starts at zero, and one row
    /// that never reported it unsettles the whole total.
    fn new(snapshot: &Snapshot) -> Self {
        Self {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            reasoning: snapshot.tokens.reasoning().map(|_| 0),
            request_count: snapshot.request_count.map(|_| 0),
            billable_web_search_calls: 0,
            cost: 0.0,
        }
    }

    fn add_model(&mut self, model: &ModelAggregate) -> Result<(), SnapshotError> {
        let sum = |running: u64, added: u64| running.checked_add(added).ok_or(SnapshotError::Malformed);
        // Anything unknown makes the total unknown: a total that silently treats "not reported"
        // as zero reads as a fact.
        let add_optional = |first: Option<u64>, second: Option<u64>| match (first, second) {
            (Some(first), Some(second)) => sum(first, second).map(Some),
            _ => Ok(None),
        };
        self.cost += model.cost.amount();
        if !self.cost.is_finite() {
            return Err(SnapshotError::Malformed);
        }
        self.input = sum(self.input, model.tokens.input())?;
        self.output = sum(self.output, model.tokens.output())?;
        self.cache_read = sum(self.cache_read, model.tokens.cache_read())?;
        self.cache_write = sum(self.cache_write, model.tokens.cache_write())?;
        self.reasoning = add_optional(self.reasoning, model.tokens.reasoning())?;
        self.request_count = add_optional(self.request_count, model.request_count)?;
        self.billable_web_search_calls = sum(self.billable_web_search_calls, model.billable_web_search_calls)?;
        Ok(())
    }

    fn agrees_with(&self, snapshot: &Snapshot) -> Result<(), SnapshotError> {
        let claimed = snapshot.cost.amount();
        let tolerance = (claimed * 1e-12).max(1e-12);
        let counts_agree = UsageTokens::from_parsed(
            self.input,
            self.output,
            self.cache_read,
            self.cache_write,
            self.reasoning,
        ) == snapshot.tokens
            && self.request_count == snapshot.request_count
            && self.billable_web_search_calls == snapshot.billable_web_search_calls;
        if !counts_agree || (self.cost - claimed).abs() > tolerance {
            return Err(SnapshotError::Malformed);
        }
        Ok(())
    }
}

/// Whether two snapshots hold the same ledger as far as the rollback shape can see it.
#[must_use]
pub fn rollback_projection_eql(first: &Snapshot, second: &Snapshot) -> bool {
    billing_projection_eql(first, second)
        && first.api_duration_complete == second.api_duration_complete
        && first.wall_duration_complete == second.wall_duration_complete
        && first.code_complete == second.code_complete
        && first.api_duration == second.api_duration
        && first.wall_duration == second.wall_duration
        && first.lines_added == second.lines_added
        && first.lines_removed == second.lines_removed
}

/// Whether two snapshots bill the same.
///
/// This is the projection a rollback compares, and it deliberately ignores the
/// counts the rollback shape cannot carry: a session restored from an older
/// shape has to compare equal to itself.
#[must_use]
pub fn billing_projection_eql(first: &Snapshot, second: &Snapshot) -> bool {
    let models_agree = first.models.len() == second.models.len()
        && first.models.iter().zip(&second.models).all(|(left, right)| {
            left.model == right.model
                && left.first_sequence == right.first_sequence
                && left.cost == right.cost
                && left.tokens.same_apart_from_reasoning(right.tokens)
                && left.billable_web_search_calls == right.billable_web_search_calls
        });
    let pending_agrees = first.pending.len() == second.pending.len()
        && first.pending.iter().zip(&second.pending).all(|(left, right)| {
            left.id == right.id
                && left.sequence == right.sequence
                && left.origin == right.origin
                && left.team == right.team
        });
    first.billing == second.billing
        && first.next_sequence == second.next_sequence
        && first.settled_through_sequence == second.settled_through_sequence
        && first.cost == second.cost
        && first.tokens.same_apart_from_reasoning(second.tokens)
        && first.billable_web_search_calls == second.billable_web_search_calls
        && models_agree
        && pending_agrees
}

/// Writes a snapshot in either frozen shape.
///
/// Anything richer than the rollback shape goes beside the session instead of inside it, so that
/// shape stays frozen.
///
/// # Errors
///
/// Whatever [`validate`] answers, because a ledger that contradicts itself is
/// not written down.
pub fn write_snapshot(out: &mut String, snapshot: &Snapshot, shape: Shape) -> Result<(), SnapshotError> {
    validate(snapshot)?;
    let rich = shape == Shape::Rich;
    out.push_str(if rich {
        "{\"schema_version\":2,\"billing\":"
    } else {
        "{\"billing\":"
    });
    push_json_string(out, snapshot.billing.label());
    write!(
        out,
        ",\"api_duration_complete\":{},\"wall_duration_complete\":{},\"code_complete\":{},\"next_sequence\":{},\"settled_through_sequence\":{},\"api_duration_ms\":{},\"wall_duration_ms\":{},\"total_cost\":{},\"input_tokens\":{},\"output_tokens\":{},\"cache_read_tokens\":{},\"cache_write_tokens\":{}",
        snapshot.api_duration_complete,
        snapshot.wall_duration_complete,
        snapshot.code_complete,
        snapshot.next_sequence.get(),
        snapshot.settled_through_sequence,
        millis(snapshot.api_duration),
        millis(snapshot.wall_duration),
        snapshot.cost.amount(),
        snapshot.tokens.input(),
        snapshot.tokens.output(),
        snapshot.tokens.cache_read(),
        snapshot.tokens.cache_write(),
    )
    .expect(WRITE_CANNOT_FAIL);
    if rich {
        write_counts(out, snapshot.tokens.reasoning(), snapshot.request_count);
    }
    write!(
        out,
        ",\"billable_web_search_calls\":{},\"lines_added\":{},\"lines_removed\":{},\"models\":[",
        snapshot.billable_web_search_calls, snapshot.lines_added, snapshot.lines_removed,
    )
    .expect(WRITE_CANNOT_FAIL);
    for (index, model) in snapshot.models.iter().enumerate() {
        out.push_str(if index > 0 { ",{\"model\":" } else { "{\"model\":" });
        push_json_string(out, model.model.as_str());
        write!(
            out,
            ",\"first_sequence\":{},\"total_cost\":{},\"input_tokens\":{},\"output_tokens\":{},\"cache_read_tokens\":{},\"cache_write_tokens\":{}",
            model.first_sequence.get(),
            model.cost.amount(),
            model.tokens.input(),
            model.tokens.output(),
            model.tokens.cache_read(),
            model.tokens.cache_write(),
        )
        .expect(WRITE_CANNOT_FAIL);
        if rich {
            write_counts(out, model.tokens.reasoning(), model.request_count);
        }
        write!(
            out,
            ",\"billable_web_search_calls\":{}}}",
            model.billable_web_search_calls
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    out.push_str("],\"pending\":[");
    for (index, pending) in snapshot.pending.iter().enumerate() {
        out.push_str(if index > 0 { ",{\"id\":" } else { "{\"id\":" });
        push_json_string(out, pending.id.as_str());
        write!(out, ",\"sequence\":{},\"origin\":", pending.sequence.get()).expect(WRITE_CANNOT_FAIL);
        push_json_string(out, pending.origin.as_str());
        out.push_str(",\"team\":");
        match &pending.team {
            Some(team) => push_json_string(out, team.as_str()),
            None => out.push_str("null"),
        }
        if rich {
            out.push_str(",\"observed_at_ms\":");
            write_optional(out, pending.observed_at.map(UnixMillis::as_millis));
        }
        out.push('}');
    }
    if rich {
        out.push_str("],\"publication_backlog\":[");
        for (index, record) in snapshot.publication_backlog.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            record_codec::write(out, record);
        }
        out.push_str("],\"incidents\":[");
        for (index, incident) in snapshot.incidents.iter().enumerate() {
            write!(
                out,
                "{}{{\"occurred_at_ms\":{},\"completeness\":\"{}\"}}",
                if index > 0 { "," } else { "" },
                incident.occurred_at.as_millis(),
                incident.kind.label(),
            )
            .expect(WRITE_CANNOT_FAIL);
        }
    }
    out.push_str("]}");
    Ok(())
}

fn write_counts(out: &mut String, reasoning: Option<u64>, requests: Option<u64>) {
    out.push_str(",\"reasoning_tokens\":");
    write_optional(out, reasoning);
    out.push_str(",\"request_count\":");
    write_optional(out, requests);
}

fn write_optional(out: &mut String, value: Option<impl Display>) {
    match value {
        Some(number) => write!(out, "{number}").expect(WRITE_CANNOT_FAIL),
        None => out.push_str("null"),
    }
}

/// A duration as the millisecond count it was built from.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Reads either shape.
///
/// Which shape it is comes from the field count and nothing else, which is what
/// makes both frozen: a shape that grew a field would be read as neither.
///
/// # Errors
///
/// [`SnapshotError::CapacityExceeded`] when there are more rows than a ledger
/// may hold, and [`SnapshotError::Malformed`] for everything else, including a
/// ledger that reads back fine but does not add up.
pub fn parse_snapshot_value(value: &Value) -> Result<Snapshot, SnapshotError> {
    let snapshot = parse_snapshot_fields(value)?;
    validate(&snapshot)?;
    Ok(snapshot)
}

/// Reads a persisted usage ledger the way an older runtime may still have written it.
///
/// Only historical separate-cache accounting may become unavailable; malformed
/// or versioned snapshots remain errors. When cache totals no longer validate on
/// an unversioned rollback shape, the answer is an empty legacy ledger rather
/// than a refusal.
///
/// # Errors
///
/// Same as [`parse_snapshot_value`], except invalid cache totals on the
/// eighteen-field rollback shape load as [`Completeness::Legacy`] instead.
pub fn parse_legacy_snapshot(value: &Value) -> Result<Snapshot, SnapshotError> {
    let unversioned = matches!(value, Value::Object(fields) if fields.len() == ROLLBACK_FIELDS);
    let snapshot = parse_snapshot_fields(value)?;
    if validate_contract(&snapshot, unversioned)? {
        Ok(snapshot)
    } else {
        Ok(Snapshot::legacy())
    }
}

fn parse_snapshot_fields(value: &Value) -> Result<Snapshot, SnapshotError> {
    let fields = match value {
        Value::Object(fields) if fields.len() == ROLLBACK_FIELDS => fields,
        Value::Object(fields) if fields.len() == RICH_FIELDS && count(fields, "schema_version")? == 2 => fields,
        _ => return Err(SnapshotError::Malformed),
    };
    let legacy = fields.len() == ROLLBACK_FIELDS;
    let (Some(Value::Array(model_rows)), Some(Value::Array(pending_rows))) =
        (fields.get("models"), fields.get("pending"))
    else {
        return Err(SnapshotError::Malformed);
    };
    let billing = Completeness::parse(text(fields, "billing")?).ok_or(SnapshotError::Malformed)?;
    let next_sequence = sequence(fields, "next_sequence")?;
    let tokens = tokens(fields, legacy)?;
    if model_rows.len() > MAX_MODELS || pending_rows.len() > MAX_PENDING_GENERATIONS {
        return Err(SnapshotError::CapacityExceeded);
    }
    Ok(Snapshot {
        billing,
        api_duration_complete: boolean(fields, "api_duration_complete")?,
        wall_duration_complete: boolean(fields, "wall_duration_complete")?,
        code_complete: boolean(fields, "code_complete")?,
        next_sequence,
        settled_through_sequence: count(fields, "settled_through_sequence")?,
        api_duration: Duration::from_millis(count(fields, "api_duration_ms")?),
        wall_duration: Duration::from_millis(count(fields, "wall_duration_ms")?),
        cost: cost(fields)?,
        tokens,
        request_count: optional_count(fields, "request_count", legacy)?,
        billable_web_search_calls: count(fields, "billable_web_search_calls")?,
        lines_added: count(fields, "lines_added")?,
        lines_removed: count(fields, "lines_removed")?,
        models: model_rows
            .iter()
            .map(|row| parse_model(row, legacy))
            .collect::<Result<_, _>>()?,
        pending: pending_rows
            .iter()
            .map(|row| parse_pending(row, legacy))
            .collect::<Result<_, _>>()?,
        publication_backlog: rich_rows(fields, "publication_backlog", MAX_PUBLICATION_BACKLOG, legacy, |row| {
            record_codec::parse(row).map_err(|_| SnapshotError::Malformed)
        })?,
        incidents: rich_rows(fields, "incidents", MAX_USAGE_INCIDENTS, legacy, |row| {
            let entry = object(row, 2)?;
            let kind = IncidentKind::parse(text(entry, "completeness")?).ok_or(SnapshotError::Malformed)?;
            Ok(Incident {
                occurred_at: millis_field(entry, "occurred_at_ms")?,
                kind,
            })
        })?,
    })
}

fn parse_model(row: &Value, legacy: bool) -> Result<ModelAggregate, SnapshotError> {
    let fields = object(row, if legacy { 8 } else { 10 })?;
    Ok(ModelAggregate {
        model: ModelId::new(text(fields, "model")?).map_err(|_| SnapshotError::Malformed)?,
        first_sequence: sequence(fields, "first_sequence")?,
        cost: cost(fields)?,
        tokens: tokens(fields, legacy)?,
        request_count: optional_count(fields, "request_count", legacy)?,
        billable_web_search_calls: count(fields, "billable_web_search_calls")?,
    })
}

fn parse_pending(row: &Value, legacy: bool) -> Result<PendingGeneration, SnapshotError> {
    let fields = object(row, if legacy { 4 } else { 5 })?;
    let team = match fields.get("team").ok_or(SnapshotError::Malformed)? {
        Value::Null => None,
        Value::String(raw) => Some(TeamName::new(raw.clone()).ok_or(SnapshotError::Malformed)?),
        _ => return Err(SnapshotError::Malformed),
    };
    Ok(PendingGeneration {
        id: GenerationId::parse(text(fields, "id")?).map_err(|_| SnapshotError::Malformed)?,
        sequence: sequence(fields, "sequence")?,
        origin: GatewayOrigin::new(text(fields, "origin")?).ok_or(SnapshotError::Malformed)?,
        team,
        observed_at: match fields.get("observed_at_ms") {
            _ if legacy => None,
            Some(Value::Null) => None,
            _ => Some(millis_field(fields, "observed_at_ms")?),
        },
    })
}

/// A list only the rich shape carries, read one row at a time.
fn rich_rows<T>(
    fields: &Map<String, Value>,
    key: &str,
    max: usize,
    legacy: bool,
    parse: impl Fn(&Value) -> Result<T, SnapshotError>,
) -> Result<Vec<T>, SnapshotError> {
    if legacy {
        return Ok(Vec::new());
    }
    match fields.get(key) {
        Some(Value::Array(rows)) if rows.len() <= max => rows.iter().map(parse).collect(),
        _ => Err(SnapshotError::Malformed),
    }
}

fn tokens(fields: &Map<String, Value>, legacy: bool) -> Result<UsageTokens, SnapshotError> {
    Ok(UsageTokens::from_parsed(
        count(fields, "input_tokens")?,
        count(fields, "output_tokens")?,
        count(fields, "cache_read_tokens")?,
        count(fields, "cache_write_tokens")?,
        optional_count(fields, "reasoning_tokens", legacy)?,
    ))
}

fn object(row: &Value, expected: usize) -> Result<&Map<String, Value>, SnapshotError> {
    match row {
        Value::Object(fields) if fields.len() == expected => Ok(fields),
        _ => Err(SnapshotError::Malformed),
    }
}

fn text<'a>(fields: &'a Map<String, Value>, key: &str) -> Result<&'a str, SnapshotError> {
    fields.get(key).and_then(Value::as_str).ok_or(SnapshotError::Malformed)
}

fn boolean(fields: &Map<String, Value>, key: &str) -> Result<bool, SnapshotError> {
    fields.get(key).and_then(Value::as_bool).ok_or(SnapshotError::Malformed)
}

fn count(fields: &Map<String, Value>, key: &str) -> Result<u64, SnapshotError> {
    fields.get(key).and_then(Value::as_u64).ok_or(SnapshotError::Malformed)
}

fn sequence(fields: &Map<String, Value>, key: &str) -> Result<Sequence, SnapshotError> {
    Sequence::new(count(fields, key)?).ok_or(SnapshotError::Malformed)
}

fn millis_field(fields: &Map<String, Value>, key: &str) -> Result<UnixMillis, SnapshotError> {
    i64::try_from(count(fields, key)?)
        .map(UnixMillis::new)
        .map_err(|_| SnapshotError::Malformed)
}

fn cost(fields: &Map<String, Value>) -> Result<GenerationCost, SnapshotError> {
    fields
        .get("total_cost")
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number >= 0.0)
        .and_then(GenerationCost::new)
        .ok_or(SnapshotError::Malformed)
}

/// A count the rollback shape never carried.
///
/// The rich shape has to hold the field even when the answer is "never
/// reported", so a missing key is a malformed snapshot rather than a null.
fn optional_count(fields: &Map<String, Value>, key: &str, legacy: bool) -> Result<Option<u64>, SnapshotError> {
    if legacy {
        return Ok(None);
    }
    match fields.get(key).ok_or(SnapshotError::Malformed)? {
        Value::Null => Ok(None),
        _ => count(fields, key).map(Some),
    }
}

#[cfg(test)]
mod tests;
