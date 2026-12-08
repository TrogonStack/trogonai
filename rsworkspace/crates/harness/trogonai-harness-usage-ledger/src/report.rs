//! What a person is shown when they ask what this has cost.
//!
//! Two words carry the honesty. [`Coverage`] is how much of the window the runtime was
//! watching, and [`Completeness`] is how much of what it watched it can account
//! for. A window the runtime only started watching halfway through is not the same as a
//! window in which nothing was spent, and neither is the same as a window whose
//! records went missing.

pub mod snapshot;

pub use crate::constants::UNKNOWN_DATE;
use crate::constants::{MAX_MODEL_BYTES, MAX_MODELS, MONTH_NAMES};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::time::Duration;

use trogonai_harness_types::time::{CivilDate, UnixMillis};
use trogonai_harness_types::{GenerationCost, GenerationRecord, ModelId};

/// How far back a report looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    /// This session, however long it has been running.
    Session,
    /// The last 24 hours.
    Hours24,
    /// The last 7 days.
    Days7,
    /// The last 30 days.
    Days30,
}

impl Scope {
    /// How the scope is titled on screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "Session",
            Self::Hours24 => "24 hours",
            Self::Days7 => "7 days",
            Self::Days30 => "30 days",
        }
    }

    /// How the scope is spelled as a command-line value.
    ///
    /// The session scope has no spelling because it is the default: asking for
    /// it is asking for nothing.
    #[must_use]
    pub const fn cli_value(self) -> Option<&'static str> {
        match self {
            Self::Session => None,
            Self::Hours24 => Some("24h"),
            Self::Days7 => Some("7d"),
            Self::Days30 => Some("30d"),
        }
    }

    /// How long a window this scope opens, for the scopes that are windows.
    ///
    /// The session scope is not a window: it starts when the session started,
    /// which no fixed duration can express.
    const fn window(self) -> Option<Duration> {
        match self {
            Self::Session => None,
            Self::Hours24 => Some(Duration::from_secs(24 * 60 * 60)),
            Self::Days7 => Some(Duration::from_secs(7 * 24 * 60 * 60)),
            Self::Days30 => Some(Duration::from_secs(30 * 24 * 60 * 60)),
        }
    }

    /// The next scope in, saturating at the session.
    #[must_use]
    pub const fn previous(self) -> Self {
        match self {
            Self::Session | Self::Hours24 => Self::Session,
            Self::Days7 => Self::Hours24,
            Self::Days30 => Self::Days7,
        }
    }

    /// The next scope out, saturating at 30 days.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Session => Self::Hours24,
            Self::Hours24 => Self::Days7,
            Self::Days7 | Self::Days30 => Self::Days30,
        }
    }
}

/// The UTC calendar date at a moment, spelled the way a report prints it.
///
/// Answers `None` for a moment before the epoch, which is a clock that is wrong rather than a
/// date worth printing.
#[must_use]
pub fn utc_date_label(at: UnixMillis) -> Option<String> {
    if at.as_millis() < 0 {
        return None;
    }
    let date = CivilDate::from_unix_millis(at.as_millis());
    let month = MONTH_NAMES.get(usize::try_from(date.month).ok()?.checked_sub(1)?)?;
    Some(format!("{month} {}, {}", date.day, date.year))
}

/// How much of what the runtime watched it can account for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Completeness {
    /// Every billable generation in the window has an authoritative record.
    Complete,
    /// Some generations are known by identity and not yet reconciled.
    Pending,
    /// Something was billed that runtime cannot produce a record for.
    Incomplete,
    /// The session predates usage accounting, so there is nothing to account.
    Legacy,
}

impl Completeness {
    /// The name this goes by on disk and in JSON.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Pending => "pending",
            Self::Incomplete => "incomplete",
            Self::Legacy => "legacy",
        }
    }

    /// Reads a name back off disk.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Complete, Self::Pending, Self::Incomplete, Self::Legacy]
            .into_iter()
            .find(|completeness| completeness.label() == text)
    }
}

/// How much of the window the runtime was watching at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Coverage {
    /// The runtime was not yet watching when the window closed.
    NotStarted,
    /// The runtime started watching partway through the window.
    Partial,
    /// The runtime was watching for the whole window.
    Full,
}

impl Coverage {
    /// How much of the window the runtime was watching, as a script reads it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Partial => "partial",
            Self::Full => "full",
        }
    }
}

/// Why a window stopped being fully accountable, and when.
///
/// Only the two answers that say something went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IncidentKind {
    /// A generation identity was recorded but never reconciled.
    Pending,
    /// Billing may have happened with no recoverable record.
    Incomplete,
}

impl IncidentKind {
    /// The name this goes by on disk.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Incomplete => "incomplete",
        }
    }

    /// Reads a name back off disk.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Pending, Self::Incomplete]
            .into_iter()
            .find(|kind| kind.label() == text)
    }
}

/// One moment at which a window lost its account of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Incident {
    /// When it happened.
    pub occurred_at: UnixMillis,
    /// What was lost.
    pub kind: IncidentKind,
}

impl Incident {
    /// Whether this incident is one a report may be handed.
    ///
    /// What kind of incident it is has become the type's business, so all that is left is the
    /// moment.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.occurred_at.as_millis() >= 0
    }
}

/// A generation the runtime knows the identity of and not yet the cost of.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PendingMarker {
    /// Which generation.
    pub id: trogonai_harness_types::GenerationId,
    /// When the runtime first saw it.
    pub observed_at: UnixMillis,
}

impl PendingMarker {
    /// Whether this marker is one a report may be handed.
    ///
    /// The identity carries its own validity, so all that is left is the moment.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.observed_at.as_millis() >= 0
    }
}

/// Something worth telling the profile ledger about.
#[derive(Debug, Clone, PartialEq)]
pub enum ProfileEvent {
    /// A generation the runtime has the full account of.
    Generation(GenerationRecord),
    /// A generation the runtime has only the identity of.
    Pending(PendingMarker),
    /// A moment the account broke.
    Incident(Incident),
}

/// Token counts summed across generations.
///
/// Distinct from [`trogonai_harness_types::GenerationTokens`], which describes one generation
/// and derives its totals from its parts. A sum cannot derive them: the moment
/// one generation reports no reasoning count the reasoning total is unknowable,
/// but the output those tokens contributed is still known, so the output total
/// and the reasoning total are carried separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UsageTokens {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: Option<u64>,
}

impl UsageTokens {
    /// Nothing was spent.
    pub const ZERO: Self = Self {
        input: 0,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        reasoning: None,
    };

    /// Raw counts as they were read off disk, before a contract check decides
    /// whether they still add up.
    #[must_use]
    pub(crate) fn from_parsed(
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        reasoning: Option<u64>,
    ) -> Self {
        Self {
            input,
            output,
            cache_read,
            cache_write,
            reasoning,
        }
    }

    /// Sums that hold together, or `None` for a set that contradicts itself.
    ///
    /// The input total includes what was served from cache and what was written
    /// to it, so the two cache counts have to fit inside it together. See
    #[must_use]
    pub fn new(input: u64, output: u64, cache_read: u64, cache_write: u64, reasoning: Option<u64>) -> Option<Self> {
        if cache_read.checked_add(cache_write)? > input {
            return None;
        }
        if reasoning.is_some_and(|count| count > output) {
            return None;
        }
        input.checked_add(output)?;
        Some(Self {
            input,
            output,
            cache_read,
            cache_write,
            reasoning,
        })
    }

    /// What one generation spent.
    #[must_use]
    pub const fn of(record: &GenerationRecord) -> Self {
        Self {
            input: record.tokens.input(),
            output: record.tokens.output(),
            cache_read: record.tokens.cache_read(),
            cache_write: record.tokens.cache_write(),
            reasoning: record.tokens.reasoning(),
        }
    }

    /// Everything charged for reading, cache included.
    #[must_use]
    pub const fn input(&self) -> u64 {
        self.input
    }

    /// Everything charged for writing, reasoning included.
    #[must_use]
    pub const fn output(&self) -> u64 {
        self.output
    }

    /// Tokens served from cache rather than re-read.
    #[must_use]
    pub const fn cache_read(&self) -> u64 {
        self.cache_read
    }

    /// Tokens written into the cache.
    #[must_use]
    pub const fn cache_write(&self) -> u64 {
        self.cache_write
    }

    /// Reasoning tokens, when every generation in the sum reported them.
    #[must_use]
    pub const fn reasoning(&self) -> Option<u64> {
        self.reasoning
    }

    /// The same tokens, counting reasoning the way another source counted it.
    ///
    /// `None` when the other source's count does not fit inside this one's
    /// output, which is the one way the two can disagree about a total they
    /// otherwise share.
    #[must_use]
    pub fn with_reasoning(self, reasoning: Option<u64>) -> Option<Self> {
        Self::new(self.input, self.output, self.cache_read, self.cache_write, reasoning)
    }

    /// Nothing was spent, by a source that counts reasoning.
    pub(crate) const COUNTED_ZERO: Self = Self {
        reasoning: Some(0),
        ..Self::ZERO
    };

    /// Whether two sums agree on everything but the reasoning count.
    pub(crate) fn same_apart_from_reasoning(self, other: Self) -> bool {
        Self {
            reasoning: None,
            ..self
        } == Self {
            reasoning: None,
            ..other
        }
    }

    /// Read and written together, which fits by construction.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.input + self.output
    }
}

/// What a set of generations spent, together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Totals {
    /// The tokens.
    pub tokens: UsageTokens,
    /// How many generations, when the source counts them.
    pub requests: Option<u64>,
    /// What they cost.
    pub cost: GenerationCost,
}

/// What one model spent inside a report.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelUsage {
    /// Which model.
    pub model: ModelId,
    /// What it spent.
    pub totals: Totals,
}

/// What a session did that is not a token count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionActivity {
    /// Whether every gateway call contributed to the API duration.
    pub api_duration_complete: bool,
    /// Whether the wall duration covers the whole session.
    pub wall_duration_complete: bool,
    /// Whether every committed edit contributed to the line counts.
    pub code_complete: bool,
    /// Time spent inside gateway calls.
    pub api_duration: Duration,
    /// Time the session has been open.
    pub wall_duration: Duration,
    /// Lines the session committed.
    pub lines_added: u64,
    /// Lines the session removed.
    pub lines_removed: u64,
}

/// One model's row of a session's own aggregate.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionModelSource {
    /// Which model.
    pub model: ModelId,
    /// What it spent.
    pub tokens: UsageTokens,
    /// How many generations, when the session counted them.
    pub requests: Option<u64>,
    /// What it cost.
    pub cost: GenerationCost,
}

/// A session's own aggregate, as the ledger keeps it.
///
/// Session arithmetic is copied into the report rather than rebuilt from the
/// model rows: the ledger is the authority on what the session spent, and a
/// report that recomputed it would quietly disagree with the ledger whenever a
/// model row was dropped for capacity.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSource<'a> {
    /// When the report is being taken.
    pub snapshot_time: UnixMillis,
    /// When the session started.
    pub session_started_at: UnixMillis,
    /// How much of the session the ledger can account for.
    pub completeness: Completeness,
    /// What the session spent.
    pub tokens: UsageTokens,
    /// How many generations, when the ledger counted them.
    pub requests: Option<u64>,
    /// What the session cost.
    pub cost: GenerationCost,
    /// The per-model breakdown.
    pub models: &'a [SessionModelSource],
    /// What the session did besides spend tokens.
    pub activity: SessionActivity,
}

/// A finished report.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// How far back it looked.
    pub scope: Scope,
    /// When it was taken.
    pub snapshot_time: UnixMillis,
    /// The earliest moment inside the window.
    pub window_start: UnixMillis,
    /// When the runtime started watching, when that is inside living memory.
    pub coverage_started_at: Option<UnixMillis>,
    /// How much of the window the runtime was watching.
    pub coverage: Coverage,
    /// How much of what it watched it can account for.
    pub completeness: Completeness,
    /// The totals, absent when there is nothing to total.
    pub totals: Option<Totals>,
    /// The per-model breakdown, heaviest first.
    pub models: Vec<ModelUsage>,
    /// What the session did, on a session report.
    pub session_activity: Option<SessionActivity>,
}

/// Why a report could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
    /// A generation was not one a report can account for.
    #[error("a generation fact is not one a report can account for")]
    InvalidGenerationFact,
    /// The window the report was asked for is not a window.
    #[error("the report window does not describe a stretch of time")]
    InvalidSnapshotTime,
    /// The report would break down more models than it carries.
    #[error("a report breaks down at most {MAX_MODELS} models")]
    UsageCapacityExceeded,
    /// A total would not fit in the number that has to hold it.
    #[error("a usage total does not fit")]
    UsageOverflow,
}

/// Whether a model slug is one a report will print.
///
/// Everything else those two checked is carried by the types now; a slug is still a slug,
/// because [`ModelId`] is any non-empty string and a report puts this one on a terminal.
#[must_use]
pub fn is_reportable_model(model: &ModelId) -> bool {
    is_bounded_label(model.as_str(), MAX_MODEL_BYTES)
}

/// Non-empty printable ASCII with no spaces, no longer than `max`: what may go on a terminal
/// unescaped and cannot be read as two words.
pub(crate) fn is_bounded_label(raw: &str, max: usize) -> bool {
    !raw.is_empty() && raw.len() <= max && raw.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Whether a generation is one a report can account for.
///
/// The identity, the cost and the token counts all carry their own validity now, so what is
/// left is the model slug and a creation time that is not before the epoch.
#[must_use]
pub fn is_reportable(record: &GenerationRecord) -> bool {
    record.created_at.as_millis() >= 0 && is_reportable_model(&record.model)
}

/// Turns a session's own aggregate into the same report rolling usage produces.
///
/// # Errors
///
/// Answers [`BuildError`] when the times do not describe a window, when a model
/// row is not one a report can print, or when a total does not fit.
pub fn build_session_snapshot(source: &SessionSource<'_>) -> Result<Snapshot, BuildError> {
    if source.snapshot_time.as_millis() < 0
        || source.session_started_at.as_millis() < 0
        || source.session_started_at > source.snapshot_time
    {
        return Err(BuildError::InvalidSnapshotTime);
    }

    if source.completeness == Completeness::Legacy {
        let mut snapshot = empty_snapshot(
            Scope::Session,
            source.snapshot_time,
            source.session_started_at,
            Some(source.session_started_at),
            Coverage::Full,
            source.completeness,
        );
        snapshot.session_activity = Some(source.activity);
        return Ok(snapshot);
    }
    if source.models.len() > MAX_MODELS {
        return Err(BuildError::UsageCapacityExceeded);
    }

    let mut models: Vec<ModelUsage> = Vec::with_capacity(source.models.len());
    for row in source.models {
        if !is_reportable_model(&row.model) {
            return Err(BuildError::InvalidGenerationFact);
        }
        models.push(ModelUsage {
            model: row.model.clone(),
            totals: Totals {
                tokens: row.tokens,
                requests: row.requests,
                cost: row.cost,
            },
        });
    }
    sort_by_weight(&mut models);

    Ok(Snapshot {
        scope: Scope::Session,
        snapshot_time: source.snapshot_time,
        window_start: source.session_started_at,
        coverage_started_at: Some(source.session_started_at),
        coverage: Coverage::Full,
        completeness: source.completeness,
        totals: Some(Totals {
            tokens: source.tokens,
            requests: source.requests,
            cost: source.cost,
        }),
        models,
        session_activity: Some(source.activity),
    })
}

/// Builds a rolling report from generations the gateway already accounted for.
///
/// The window is closed at its start and open at its end, so a generation
/// created at the instant the report is taken belongs to the next report rather
/// than to two of them.
///
/// # Errors
///
/// Answers [`BuildError`] when the scope is not a window, when a moment is
/// before the epoch, when a generation is not one a report can account for,
/// when more models appear than a report carries, or when a total does not fit.
pub fn build_rolling_snapshot(
    scope: Scope,
    snapshot_time: UnixMillis,
    coverage_started_at: Option<UnixMillis>,
    facts: &[GenerationRecord],
    incidents: &[Incident],
) -> Result<Snapshot, BuildError> {
    let window = scope.window().ok_or(BuildError::InvalidSnapshotTime)?;
    if snapshot_time.as_millis() < 0 {
        return Err(BuildError::InvalidSnapshotTime);
    }
    let window_millis = i64::try_from(window.as_millis()).map_err(|_| BuildError::InvalidSnapshotTime)?;
    let window_start = snapshot_time
        .as_millis()
        .checked_sub(window_millis)
        .map(UnixMillis::new)
        .ok_or(BuildError::InvalidSnapshotTime)?;

    let mut visible_started_at = coverage_started_at;
    if let Some(started_at) = coverage_started_at {
        if started_at.as_millis() < 0 {
            return Err(BuildError::InvalidSnapshotTime);
        }
        if started_at > snapshot_time {
            visible_started_at = None;
        }
    }

    let mut completeness = Completeness::Complete;
    for incident in incidents {
        if incident.occurred_at < window_start || incident.occurred_at >= snapshot_time {
            continue;
        }
        completeness = match incident.kind {
            IncidentKind::Incomplete => Completeness::Incomplete,
            IncidentKind::Pending => {
                if completeness == Completeness::Complete {
                    Completeness::Pending
                } else {
                    completeness
                }
            }
        };
    }

    let coverage = match visible_started_at {
        Some(started_at) if started_at <= window_start => Coverage::Full,
        Some(_) => Coverage::Partial,
        None => Coverage::NotStarted,
    };
    if coverage == Coverage::NotStarted {
        return Ok(empty_snapshot(
            scope,
            snapshot_time,
            window_start,
            None,
            Coverage::NotStarted,
            completeness,
        ));
    }

    let mut seen: HashMap<&str, &GenerationRecord> = HashMap::new();
    let mut model_indexes: HashMap<&str, usize> = HashMap::new();
    let mut model_rows: Vec<(&ModelId, Accumulator)> = Vec::new();
    let mut totals = Accumulator::new();

    for fact in facts {
        if !is_reportable(fact) {
            return Err(BuildError::InvalidGenerationFact);
        }
        if fact.created_at.as_millis() < window_start.as_millis()
            || fact.created_at.as_millis() >= snapshot_time.as_millis()
        {
            continue;
        }
        match seen.entry(fact.id.as_str()) {
            Entry::Occupied(first) => {
                if *first.get() != fact {
                    completeness = Completeness::Incomplete;
                }
                continue;
            }
            Entry::Vacant(slot) => {
                slot.insert(fact);
            }
        }

        totals.add(fact)?;
        let index = if let Some(index) = model_indexes.get(fact.model.as_str()) {
            *index
        } else {
            if model_rows.len() == MAX_MODELS {
                return Err(BuildError::UsageCapacityExceeded);
            }
            model_rows.push((&fact.model, Accumulator::new()));
            model_indexes.insert(fact.model.as_str(), model_rows.len() - 1);
            model_rows.len() - 1
        };
        model_rows[index].1.add(fact)?;
    }

    let mut models: Vec<ModelUsage> = Vec::with_capacity(model_rows.len());
    for (model, accumulator) in model_rows {
        models.push(ModelUsage {
            model: model.clone(),
            totals: accumulator.freeze()?,
        });
    }
    sort_by_weight(&mut models);

    Ok(Snapshot {
        scope,
        snapshot_time,
        window_start,
        coverage_started_at: visible_started_at,
        coverage,
        completeness,
        totals: Some(totals.freeze()?),
        models,
        session_activity: None,
    })
}

/// A report with nothing in it, which is not the same as a report of zero.
fn empty_snapshot(
    scope: Scope,
    snapshot_time: UnixMillis,
    window_start: UnixMillis,
    coverage_started_at: Option<UnixMillis>,
    coverage: Coverage,
    completeness: Completeness,
) -> Snapshot {
    Snapshot {
        scope,
        snapshot_time,
        window_start,
        coverage_started_at,
        coverage,
        completeness,
        totals: None,
        models: Vec::new(),
        session_activity: None,
    }
}

/// Heaviest first, then most expensive, then by name.
///
/// The name breaks the last tie so two runs over the same facts print the same
/// order, which is what lets a person read one report against another.
fn sort_by_weight(models: &mut [ModelUsage]) {
    models.sort_by(|first, second| {
        second
            .totals
            .tokens
            .total()
            .cmp(&first.totals.tokens.total())
            .then_with(|| second.totals.cost.amount().total_cmp(&first.totals.cost.amount()))
            .then_with(|| first.model.as_str().cmp(second.model.as_str()))
    });
}

/// A running sum over generations.
#[derive(Debug, Clone, Copy)]
struct Accumulator {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: Option<u64>,
    requests: u64,
    cost: f64,
}

impl Accumulator {
    /// A sum over nothing yet.
    const fn new() -> Self {
        Self {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            reasoning: Some(0),
            requests: 0,
            cost: 0.0,
        }
    }

    /// Adds one generation, or says the sum no longer fits.
    fn add(&mut self, fact: &GenerationRecord) -> Result<(), BuildError> {
        let tokens = UsageTokens::of(fact);
        self.input = sum(self.input, tokens.input())?;
        self.output = sum(self.output, tokens.output())?;
        self.cache_read = sum(self.cache_read, tokens.cache_read())?;
        self.cache_write = sum(self.cache_write, tokens.cache_write())?;
        self.requests = sum(self.requests, 1)?;
        self.reasoning = match (self.reasoning, tokens.reasoning()) {
            (Some(running), Some(reported)) => Some(sum(running, reported)?),
            _ => None,
        };
        let cost = self.cost + fact.cost.amount();
        if !cost.is_finite() {
            return Err(BuildError::UsageOverflow);
        }
        self.cost = cost;
        Ok(())
    }

    /// Closes the sum into a total.
    fn freeze(self) -> Result<Totals, BuildError> {
        let reasoning = if self.requests == 0 { None } else { self.reasoning };
        let tokens = UsageTokens::new(self.input, self.output, self.cache_read, self.cache_write, reasoning)
            .ok_or(BuildError::UsageOverflow)?;
        Ok(Totals {
            tokens,
            requests: Some(self.requests),
            cost: GenerationCost::new(self.cost).ok_or(BuildError::UsageOverflow)?,
        })
    }
}

/// Adds two counts, or says the total does not fit.
fn sum(first: u64, second: u64) -> Result<u64, BuildError> {
    first.checked_add(second).ok_or(BuildError::UsageOverflow)
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[cfg(test)]
mod tests;
