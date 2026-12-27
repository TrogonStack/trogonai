//! Read-only view of a run's journal and of the root runs of a function.
//!
//! The layout mirrors `docs/replay-semantics.md`: children `<root><sep><seq>`
//! (detached children may use `<root><sep>d<seq>`), version markers
//! `<root><sep>version<sep><change_id>`, and in-flight markers
//! `<root><sep>inflight<sep><n>`. Only `get` and `search` are issued.

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use base64::Engine;
use serde::Deserialize;
use serde::Serialize;

use crate::constants::{TAG_PARENT, TAG_TARGET};
use crate::protocol::{EffectCertainty, Promise};

pub const TAG_FN: &str = "workflow:fn";
pub const TAG_MARKER: &str = "workflow:marker";
pub const TAG_VERSION: &str = "workflow:version";
pub const ERROR_HEADER: &str = "workflow:error";
pub const TAG_EXTERNAL: &str = "workflow:external";
pub const RESERVED_NOW: &str = "durable-nats:now";
pub const RESERVED_RANDOM: &str = "durable-nats:random";
pub const MARKER_INFLIGHT: &str = "inflight";

const SEARCH_PAGE: i64 = 1000;
const SUMMARY_WIDTH: usize = 48;
const MAX_INSPECT_ENTRIES: usize = 1000;
const MAX_INFLIGHT_PROBES: usize = 64;

#[derive(Debug, Clone, Default, Serialize)]
pub struct SearchQuery {
    pub state: Option<String>,
    pub tags: HashMap<String, String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchPage {
    pub promises: Vec<Promise>,
    pub cursor: Option<String>,
}

/// Read access to promises. Implementations must only perform get and search.
#[allow(async_fn_in_trait)]
pub trait PromiseSource {
    async fn get(&self, id: &str) -> anyhow::Result<Option<Promise>>;
    async fn search(&self, query: &SearchQuery) -> anyhow::Result<SearchPage>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Separator {
    Slash,
    Dot,
}

impl Separator {
    pub const ALL: [Separator; 2] = [Separator::Slash, Separator::Dot];

    pub fn as_str(self) -> &'static str {
        match self {
            Separator::Slash => "/",
            Separator::Dot => ".",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct Seq(pub u32);

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Call,
    Detached,
    Sleep,
    Now,
    Random,
    Unknown,
}

impl fmt::Display for EntryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            EntryKind::Call => "call",
            EntryKind::Detached => "detached",
            EntryKind::Sleep => "sleep",
            EntryKind::Now => "now",
            EntryKind::Random => "random",
            EntryKind::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

/// Short human rendering of a settled value; empty while pending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct ValueSummary(String);

impl ValueSummary {
    pub fn of(promise: &Promise) -> Self {
        if promise.is_pending() {
            return ValueSummary(String::new());
        }
        let body = promise
            .value
            .data
            .as_deref()
            .map(decode_data)
            .unwrap_or_default();
        let body = truncate(&body, SUMMARY_WIDTH);
        let tag = promise
            .value
            .headers
            .as_ref()
            .and_then(|h| h.get(ERROR_HEADER))
            .map(|kind| format!("[{kind}] "))
            .unwrap_or_default();
        ValueSummary(format!("{tag}{body}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn decode_data(data: &str) -> String {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        if let Ok(bytes) = engine.decode(data) {
            if let Ok(text) = String::from_utf8(bytes) {
                return text;
            }
        }
    }
    data.to_owned()
}

fn truncate(text: &str, width: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if flat.chars().count() <= width {
        return flat;
    }
    let head: String = flat.chars().take(width.saturating_sub(3)).collect();
    format!("{head}...")
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub seq: Seq,
    pub id: String,
    pub kind: EntryKind,
    pub identity: Option<String>,
    pub state: String,
    pub value: ValueSummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionMarker {
    pub id: String,
    #[serde(rename = "changeId")]
    pub change_id: String,
    pub state: String,
    pub value: ValueSummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct InflightMarker {
    pub id: String,
    pub index: u32,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub id: String,
    pub state: String,
    pub function: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
    pub value: ValueSummary,
}

impl RunSummary {
    pub fn of(promise: &Promise) -> Self {
        RunSummary {
            id: promise.id.clone(),
            state: promise.state.clone(),
            function: function_name(promise),
            created_at: promise.created_at,
            timeout_at: promise.timeout_at,
            value: ValueSummary::of(promise),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Journal {
    pub root: RunSummary,
    pub layout: Option<Separator>,
    pub entries: Vec<Entry>,
    pub versions: Vec<VersionMarker>,
    pub inflight: Vec<InflightMarker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonKind {
    Terminal,
    Timer,
    Approval,
    NeedsIntervention,
    Interrupted,
    Child,
    Unknown,
    VersionUnavailable,
}

impl fmt::Display for ReasonKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ReasonKind::Terminal => "terminal",
            ReasonKind::Timer => "timer",
            ReasonKind::Approval => "approval",
            ReasonKind::NeedsIntervention => "needs_intervention",
            ReasonKind::Interrupted => "interrupted",
            ReasonKind::Child => "child",
            ReasonKind::Unknown => "unknown",
            ReasonKind::VersionUnavailable => "version_unavailable",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonAction {
    None,
    WaitForTimer,
    SettleApproval,
    ResolveIntervention,
    ReconcileEffect,
    InspectChild,
    CheckWorkers,
    InspectRun,
}

impl fmt::Display for ReasonAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ReasonAction::None => "none",
            ReasonAction::WaitForTimer => "wait_for_timer",
            ReasonAction::SettleApproval => "settle_approval",
            ReasonAction::ResolveIntervention => "resolve_intervention",
            ReasonAction::ReconcileEffect => "reconcile_effect",
            ReasonAction::InspectChild => "inspect_child",
            ReasonAction::CheckWorkers => "check_workers",
            ReasonAction::InspectRun => "inspect_run",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonAuthority {
    Authoritative,
    Observed,
    Unknown,
}

impl fmt::Display for ReasonAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ReasonAuthority::Authoritative => "authoritative",
            ReasonAuthority::Observed => "observed",
            ReasonAuthority::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionReason {
    pub kind: ReasonKind,
    pub action: ReasonAction,
    pub authority: ReasonAuthority,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    #[serde(default)]
    pub wait_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dispatch_at: Option<i64>,
}

impl InspectionReason {
    fn new(
        kind: ReasonKind,
        action: ReasonAction,
        authority: ReasonAuthority,
        detail: &str,
    ) -> Self {
        InspectionReason {
            kind,
            action,
            authority,
            detail: detail.to_owned(),
            state: None,
            outcome: None,
            child_id: None,
            function: None,
            wait_id: None,
            wait_ids: Vec::new(),
            timer_id: None,
            due_at: None,
            marker_id: None,
            version: None,
            subject: None,
            dispatch_count: None,
            last_dispatch_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedParking {
    pub id: String,
    pub reason: String,
    pub function: String,
    pub version: String,
    pub subject: String,
    pub dispatch_count: u64,
    pub last_dispatch_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedChild {
    pub id: String,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedTimer {
    pub id: String,
    pub state: String,
    pub due_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedWait {
    pub id: String,
    pub awaiter: String,
    pub state: String,
    pub timeout_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedInflight {
    pub marker_id: String,
    pub child_id: String,
    pub state: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionObservations {
    #[serde(default)]
    pub children: Vec<ObservedChild>,
    #[serde(default)]
    pub timers: Vec<ObservedTimer>,
    #[serde(default)]
    pub waits: Vec<ObservedWait>,
    #[serde(default)]
    pub inflight: Vec<ObservedInflight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_state: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parked: Vec<ObservedParking>,
}

/// A point-in-time explanation of a run. The root promise and retained
/// timer/wait records are authoritative. `reason` may still be unknown when
/// the retained state does not include worker registrations or capacity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInspection {
    pub root: RunSummary,
    pub observed_at: i64,
    pub reason: InspectionReason,
    pub observations: InspectionObservations,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation: Option<crate::store::CancellationRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compensation: Option<crate::store::CompensationRecord>,
    #[serde(default)]
    pub missing_evidence: Vec<String>,
    pub truncated: bool,
}

pub fn function_name(promise: &Promise) -> Option<String> {
    promise
        .tags
        .get(TAG_FN)
        .filter(|s| !s.is_empty())
        .or_else(|| promise.tags.get(TAG_TARGET).filter(|s| !s.is_empty()))
        .cloned()
}

fn classify(promise: &Promise, detached_form: bool) -> (EntryKind, Option<String>) {
    if promise.is_timer() {
        return (EntryKind::Sleep, Some("timer".to_owned()));
    }
    match function_name(promise) {
        Some(name) if name == RESERVED_NOW => (EntryKind::Now, Some(name)),
        Some(name) if name == RESERVED_RANDOM => (EntryKind::Random, Some(name)),
        Some(name) if detached_form => (EntryKind::Detached, Some(name)),
        Some(name) => (EntryKind::Call, Some(name)),
        None => (EntryKind::Unknown, None),
    }
}

fn child_entries(root: &str, seq: Seq, layout: Option<Separator>) -> Vec<(String, bool)> {
    let seps: Vec<Separator> = match layout {
        Some(s) => vec![s],
        None => Separator::ALL.to_vec(),
    };
    let mut out = Vec::new();
    for sep in seps {
        out.push((format!("{root}{}{seq}", sep.as_str()), false));
        out.push((format!("{root}{}d{seq}", sep.as_str()), true));
    }
    out
}

fn layout_of(root: &str, id: &str) -> Option<Separator> {
    Separator::ALL
        .into_iter()
        .find(|s| id.starts_with(&format!("{root}{}", s.as_str())))
}

/// Loads the root and probes its journal the way the SDKs do. Returns `None`
/// when the root does not exist.
pub async fn walk<S: PromiseSource>(source: &S, root_id: &str) -> anyhow::Result<Option<Journal>> {
    let Some(root) = source.get(root_id).await? else {
        return Ok(None);
    };

    let mut layout = None;
    let mut entries = Vec::new();
    let mut seq = Seq(0);
    'probe: loop {
        for (id, detached_form) in child_entries(root_id, seq, layout) {
            if let Some(child) = source.get(&id).await? {
                layout = layout.or_else(|| layout_of(root_id, &id));
                let (kind, identity) = classify(&child, detached_form);
                entries.push(Entry {
                    seq,
                    id,
                    kind,
                    identity,
                    state: child.state.clone(),
                    value: ValueSummary::of(&child),
                });
                seq = Seq(seq.0 + 1);
                continue 'probe;
            }
        }
        break;
    }

    let mut versions = Vec::new();
    let mut inflight = Vec::new();
    for sep in Separator::ALL {
        let prefix = format!("{root_id}{}version{}", sep.as_str(), sep.as_str());
        for p in scan_prefix(source, &prefix, HashMap::new()).await? {
            versions.push(VersionMarker {
                change_id: p.id[prefix.len()..].to_owned(),
                id: p.id.clone(),
                state: p.state.clone(),
                value: ValueSummary::of(&p),
            });
        }

        let prefix = format!("{root_id}{}inflight{}", sep.as_str(), sep.as_str());
        let tags = HashMap::from([(TAG_MARKER.to_owned(), MARKER_INFLIGHT.to_owned())]);
        for p in scan_prefix(source, &prefix, tags).await? {
            if let Ok(index) = p.id[prefix.len()..].parse::<u32>() {
                inflight.push(InflightMarker {
                    id: p.id.clone(),
                    index,
                    state: p.state.clone(),
                });
            }
        }
    }
    inflight.sort_by_key(|m| m.index);

    Ok(Some(Journal {
        root: RunSummary::of(&root),
        layout,
        entries,
        versions,
        inflight,
    }))
}

fn error_kind(promise: &Promise) -> Option<String> {
    promise
        .value
        .headers
        .as_ref()
        .and_then(|headers| headers.get(ERROR_HEADER))
        .cloned()
}

fn approval_waits(state: &crate::store::OriginState, root_id: &str) -> Vec<ObservedWait> {
    let mut dependencies: HashMap<&str, Vec<&str>> = HashMap::new();
    for (awaited, awaiters) in &state.callbacks {
        for awaiter in awaiters {
            dependencies.entry(awaiter).or_default().push(awaited);
        }
    }

    let mut waits = Vec::new();
    let mut pending = vec![root_id];
    let mut visited = BTreeSet::new();
    while let Some(awaiter) = pending.pop() {
        if !visited.insert(awaiter) {
            continue;
        }
        let Some(awaited_ids) = dependencies.get(awaiter) else {
            continue;
        };
        for &id in awaited_ids {
            let Some(promise) = state.promises.get(id).filter(|p| p.is_pending()) else {
                continue;
            };
            if promise.tags.get(TAG_EXTERNAL).map(String::as_str) == Some("true") {
                waits.push(ObservedWait {
                    id: id.to_owned(),
                    awaiter: awaiter.to_owned(),
                    state: promise.state.clone(),
                    timeout_at: promise.timeout_at,
                });
            }
            pending.push(id);
        }
    }
    waits.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.awaiter.cmp(&b.awaiter)));
    waits
}

fn collect_inflight(
    state: &crate::store::OriginState,
    owner_id: &str,
    found: &mut Vec<ObservedInflight>,
    truncated: &mut bool,
) {
    for sep in Separator::ALL {
        for index in 0..MAX_INFLIGHT_PROBES {
            let marker_id = format!("{owner_id}{}inflight{}{index}", sep.as_str(), sep.as_str());
            match state.promises.get(&marker_id) {
                Some(marker)
                    if marker.tags.get(TAG_MARKER).map(String::as_str) == Some(MARKER_INFLIGHT) =>
                {
                    if marker.state == "pending" {
                        found.push(ObservedInflight {
                            marker_id,
                            child_id: owner_id.to_owned(),
                            state: marker.state.clone(),
                        });
                    }
                }
                _ => break,
            }
            if index + 1 == MAX_INFLIGHT_PROBES {
                *truncated = true;
            }
        }
    }
}

fn terminal_reason(root: &RunSummary, promise: &Promise) -> InspectionReason {
    let kind = error_kind(promise);
    let outcome = match root.state.as_str() {
        "resolved" => "resolved",
        "rejected" if kind.as_deref() == Some("interrupted") => "interrupted",
        "rejected" => "rejected",
        "rejected_canceled" => "canceled",
        "rejected_timedout" => "timed_out",
        other => other,
    };
    let (action, authority, detail) = if outcome == "interrupted" {
        (
            ReasonAction::ReconcileEffect,
            ReasonAuthority::Unknown,
            "The root was classified as interrupted. Whether its external effect happened is unknown; reconcile it before retrying.",
        )
    } else {
        (
            ReasonAction::None,
            ReasonAuthority::Authoritative,
            "The root promise is terminal. Its retained state is authoritative.",
        )
    };
    let mut reason = InspectionReason::new(ReasonKind::Terminal, action, authority, detail);
    reason.state = Some(root.state.clone());
    reason.outcome = Some(outcome.to_owned());
    reason
}

/// Builds a point-in-time explanation from retained state. This is the same
/// read model used by the NATS `run.inspect` operation and the CLI.
pub fn inspect_state(
    state: &crate::store::OriginState,
    root_id: &str,
    now: i64,
) -> Option<RunInspection> {
    let root_promise = state.promises.get(root_id)?;
    let root_wire = root_promise.to_promise();
    let root = RunSummary::of(&root_wire);
    let mut observations = InspectionObservations {
        task_state: state.tasks.get(root_id).map(|task| task.state.clone()),
        ..InspectionObservations::default()
    };
    let mut truncated = false;
    let mut layout = None;
    let mut seq = 0u32;

    loop {
        let entries = child_entries(root_id, Seq(seq), layout);
        if seq as usize >= MAX_INSPECT_ENTRIES {
            truncated |= entries
                .iter()
                .any(|(id, _)| state.promises.contains_key(id));
            break;
        }
        let mut found = None;
        for (id, detached_form) in entries {
            if let Some(child) = state.promises.get(&id) {
                found = Some((id, detached_form, child));
                break;
            }
        }
        let Some((id, detached_form, child)) = found else {
            break;
        };
        layout = layout.or_else(|| layout_of(root_id, &id));
        let child_wire = child.to_promise();
        let (kind, identity) = classify(&child_wire, detached_form);
        observations.children.push(ObservedChild {
            id: id.clone(),
            kind,
            function: identity,
            state: child.state.clone(),
            error_kind: error_kind(&child_wire),
        });
        if child.state == "pending" && kind == EntryKind::Sleep {
            observations.timers.push(ObservedTimer {
                id: id.clone(),
                state: child.state.clone(),
                due_at: child.timeout_at,
            });
        }
        seq += 1;
    }

    if root_promise.is_pending() {
        observations.waits = approval_waits(state, root_id);
    }
    observations.timers.sort_by_key(|timer| timer.due_at);

    // A parked versioned task is direct evidence for the run or for one of
    // its children. Keep the list bounded and mark truncation.
    let mut parked = Vec::new();
    let push_parking = |id: &str, parked: &mut Vec<ObservedParking>| {
        if let Some(task) = state.tasks.get(id) {
            if let Some(parking) = task.parked.as_ref() {
                parked.push(ObservedParking {
                    id: id.to_owned(),
                    reason: parking.reason.as_str().to_owned(),
                    function: parking.function.clone(),
                    version: parking.version.clone(),
                    subject: parking.subject.clone(),
                    dispatch_count: parking.dispatch_count,
                    last_dispatch_at: parking.last_dispatch_at,
                });
            }
        }
    };
    push_parking(root_id, &mut parked);
    for child in &observations.children {
        push_parking(&child.id, &mut parked);
    }
    if parked.len() > crate::constants::MAX_PARKED_OBSERVATIONS {
        parked.truncate(crate::constants::MAX_PARKED_OBSERVATIONS);
        truncated = true;
    }
    observations.parked = parked;

    let cancellation = state.cancellations.get(root_id).cloned();
    let cancellation_won = cancellation
        .as_ref()
        .is_some_and(|record| record.winner == "canceled");
    // A reconciliation settles the effect question even while a marker stays
    // pending, so only an unreconciled cancellation rescans markers live.
    let live_inflight = if cancellation_won
        && cancellation
            .as_ref()
            .is_some_and(|record| record.reconciliation.is_none())
    {
        crate::cancellation::pending_inflight_markers(state, root_id)
    } else {
        Vec::new()
    };
    let cancellation_unknown = cancellation_won
        && (cancellation
            .as_ref()
            .is_some_and(|record| record.effect.certainty == EffectCertainty::Unknown)
            || !live_inflight.is_empty());

    if root_promise.state == "pending" || cancellation_unknown {
        collect_inflight(state, root_id, &mut observations.inflight, &mut truncated);
        for child in &observations.children {
            if child.state == "pending" || cancellation_unknown {
                collect_inflight(state, &child.id, &mut observations.inflight, &mut truncated);
            }
        }
    }
    for marker in live_inflight {
        if !observations
            .inflight
            .iter()
            .any(|observed| observed.marker_id == marker.marker_id)
        {
            observations.inflight.push(ObservedInflight {
                marker_id: marker.marker_id,
                child_id: marker.child_id,
                state: "pending".to_owned(),
            });
        }
    }
    observations.inflight.sort_by(|a, b| {
        a.child_id
            .cmp(&b.child_id)
            .then_with(|| a.marker_id.cmp(&b.marker_id))
    });

    let compensation = state.compensations.get(root_id).cloned();
    let compensation_reason = compensation.as_ref().and_then(|record| {
        let blocking = record.blocking_action_id.as_ref().and_then(|action_id| {
            record
                .actions
                .iter()
                .find(|action| &action.action_id == action_id)
        });
        let mut reason = match record.phase.as_str() {
            crate::compensation::PHASE_INTERRUPTED => {
                let detail = if root.state == "rejected_timedout" {
                    "The root deadline elapsed and the run timed out before compensation finished. Do not treat this run as cleanly rolled back."
                } else {
                    "Cancellation interrupted compensation before every action reached a terminal outcome. Do not treat this run as cleanly rolled back."
                };
                InspectionReason::new(
                    ReasonKind::Interrupted,
                    ReasonAction::ReconcileEffect,
                    ReasonAuthority::Unknown,
                    detail,
                )
            }
            crate::compensation::PHASE_NEEDS_INTERVENTION => InspectionReason::new(
                ReasonKind::NeedsIntervention,
                ReasonAction::ResolveIntervention,
                ReasonAuthority::Authoritative,
                "Compensation needs an operator resolution. The intervention record names the blocking action and allowed resolutions.",
            ),
            crate::compensation::PHASE_COMPENSATION_FAILED => {
                if record
                    .intervention
                    .as_ref()
                    .is_some_and(|intervention| intervention.status == "open")
                {
                    InspectionReason::new(
                        ReasonKind::NeedsIntervention,
                        ReasonAction::ResolveIntervention,
                        ReasonAuthority::Authoritative,
                        "Compensation failed and needs an operator resolution. The original failure and every action outcome remain retained.",
                    )
                } else {
                    let mut reason = terminal_reason(&root, &root_wire);
                    reason.detail = "The root retains its original failure. Compensation finished with compensation_failed; inspect the compensation record for action outcomes.".to_owned();
                    reason
                }
            }
            crate::compensation::PHASE_WAITING => {
                let mut reason = InspectionReason::new(
                    ReasonKind::Approval,
                    ReasonAction::SettleApproval,
                    ReasonAuthority::Authoritative,
                    "Compensation is waiting on the recorded external wait. Settle that wait to resume the blocking action.",
                );
                reason.wait_id = record.external_wait_id.clone();
                reason.wait_ids = record.external_wait_id.iter().cloned().collect();
                reason
            }
            crate::compensation::PHASE_DECLARED | crate::compensation::PHASE_RUNNING
                if root.state == "pending" =>
            {
                InspectionReason::new(
                    ReasonKind::Unknown,
                    ReasonAction::InspectRun,
                    ReasonAuthority::Observed,
                    "Compensation is open. The blocking action is recorded, but the engine does not schedule or execute it.",
                )
            }
            crate::compensation::PHASE_COMPLETED if root.state != "pending" => {
                let mut reason = terminal_reason(&root, &root_wire);
                reason.detail = "The root retains its original failure. Compensation completed; inspect the compensation record for the per-action outcomes.".to_owned();
                reason
            }
            _ => return None,
        };
        reason.state = Some(record.phase.clone());
        if let Some(action) = blocking {
            reason.child_id = Some(action.target_child_id.clone());
            reason.function = Some(action.compensation_child_id.clone());
        }
        Some(reason)
    });

    let mut missing_evidence = Vec::new();
    if let Some(Ok(archive)) = crate::archive::reference(root_promise) {
        // An archived journal is restored before this runs, so a reference
        // that is still here means the children are gone.
        if archive.state == crate::archive::ArchiveState::Deleted {
            missing_evidence.push("deleted journal".to_owned());
        }
    }
    let reason = if let Some(reason) = compensation_reason {
        reason
    } else if root.state != "pending" {
        if cancellation_unknown {
            let mut reason = InspectionReason::new(
                ReasonKind::Interrupted,
                ReasonAction::ReconcileEffect,
                ReasonAuthority::Unknown,
                "The run was canceled while a non-idempotent effect had no recorded outcome. Reconcile the effect before retrying.",
            );
            reason.state = Some(root.state.clone());
            if let Some(marker) = observations.inflight.first() {
                reason.child_id = Some(marker.child_id.clone());
                reason.marker_id = Some(marker.marker_id.clone());
            }
            reason
        } else {
            terminal_reason(&root, &root_wire)
        }
    } else if let Some(inflight) = observations.inflight.first() {
        let mut reason = InspectionReason::new(
            ReasonKind::Interrupted,
            ReasonAction::ReconcileEffect,
            ReasonAuthority::Unknown,
            "A non-idempotent effect has an in-flight marker and no recorded outcome. It may be running or interrupted; reconcile it before retrying.",
        );
        reason.child_id = Some(inflight.child_id.clone());
        reason.marker_id = Some(inflight.marker_id.clone());
        reason.state = Some(inflight.state.clone());
        reason
    } else if let Some(child) = observations
        .children
        .iter()
        .find(|child| child.error_kind.as_deref() == Some("interrupted"))
    {
        let mut reason = InspectionReason::new(
            ReasonKind::Interrupted,
            ReasonAction::ReconcileEffect,
            ReasonAuthority::Unknown,
            "The effect was classified as interrupted. Whether the provider applied it is unknown; reconcile it before retrying.",
        );
        reason.child_id = Some(child.id.clone());
        reason.function = child.function.clone();
        reason.state = Some(child.state.clone());
        reason
    } else if let Some(wait) = observations.waits.first() {
        let mut wait_ids: Vec<_> = observations
            .waits
            .iter()
            .map(|wait| wait.id.clone())
            .collect();
        wait_ids.dedup();
        let mut reason = InspectionReason::new(
            ReasonKind::Approval,
            ReasonAction::SettleApproval,
            ReasonAuthority::Authoritative,
            "A retained callback shows the run is waiting on an external approval. Settle the listed wait ID.",
        );
        reason.wait_id = Some(wait.id.clone());
        reason.wait_ids = wait_ids;
        reason.state = Some(wait.state.clone());
        reason
    } else if let Some(timer) = observations
        .timers
        .iter()
        .find(|timer| timer.state == "pending")
    {
        let mut reason = InspectionReason::new(
            ReasonKind::Timer,
            ReasonAction::WaitForTimer,
            ReasonAuthority::Authoritative,
            "A retained timer is pending. Wait until its due time; the engine owns the timer registration.",
        );
        reason.timer_id = Some(timer.id.clone());
        reason.due_at = Some(timer.due_at);
        reason.state = Some(timer.state.clone());
        reason
    } else if let Some(parked) = observations.parked.first() {
        let mut reason = InspectionReason::new(
            ReasonKind::VersionUnavailable,
            ReasonAction::CheckWorkers,
            ReasonAuthority::Observed,
            "No compatible worker has claimed the dispatched task.",
        );
        reason.child_id = Some(parked.id.clone());
        reason.function = Some(parked.function.clone());
        reason.version = Some(parked.version.clone());
        reason.subject = Some(parked.subject.clone());
        reason.dispatch_count = Some(parked.dispatch_count);
        reason.last_dispatch_at = Some(parked.last_dispatch_at);
        reason.state = Some("pending".to_owned());
        reason
    } else if let Some(child) = observations
        .children
        .iter()
        .find(|child| child.state == "pending" && child.kind == EntryKind::Call)
    {
        let mut reason = InspectionReason::new(
            ReasonKind::Child,
            ReasonAction::InspectChild,
            ReasonAuthority::Observed,
            "A journal child is pending. This observation does not prove it is the only or current blocker.",
        );
        reason.child_id = Some(child.id.clone());
        reason.function = child.function.clone();
        reason.state = Some(child.state.clone());
        reason
    } else {
        let mut reason = InspectionReason::new(
            ReasonKind::Unknown,
            ReasonAction::InspectRun,
            ReasonAuthority::Unknown,
            "Retained state does not identify the blocker. Worker registrations and capacity are not visible.",
        );
        if root.function.is_some() {
            reason.action = ReasonAction::CheckWorkers;
        }
        missing_evidence.push("current wait edge".to_owned());
        missing_evidence.push("worker registration and capacity".to_owned());
        reason
    };

    Some(RunInspection {
        root,
        observed_at: now,
        reason,
        observations,
        cancellation,
        compensation,
        missing_evidence,
        truncated,
    })
}

/// Returns promises whose id starts with `prefix`. Search pages are ordered by
/// id, so starting the cursor at the prefix skips everything before it and the
/// scan ends at the first id outside it.
async fn scan_prefix<S: PromiseSource>(
    source: &S,
    prefix: &str,
    tags: HashMap<String, String>,
) -> anyhow::Result<Vec<Promise>> {
    let mut found = Vec::new();
    let mut cursor = Some(prefix.to_owned());
    while let Some(c) = cursor {
        let page = source
            .search(&SearchQuery {
                state: None,
                tags: tags.clone(),
                limit: Some(SEARCH_PAGE),
                cursor: Some(c),
            })
            .await?;
        let mut left_prefix = false;
        for p in page.promises {
            if p.id.starts_with(prefix) {
                found.push(p);
            } else {
                left_prefix = true;
                break;
            }
        }
        cursor = if left_prefix { None } else { page.cursor };
    }
    Ok(found)
}

fn is_journal_descendant(id: &str, seen: &BTreeSet<String>) -> bool {
    id.char_indices()
        .filter(|(_, c)| *c == '/' || *c == '.')
        .any(|(i, _)| i > 0 && seen.contains(&id[..i]))
}

/// Lists root runs whose `workflow:fn` equals `function`, following cursors.
/// Children of other runs carry the same tag, so they are filtered out by
/// their `workflow:parent` tag or by having a listed run as an id prefix.
pub async fn list_runs<S: PromiseSource>(
    source: &S,
    function: &str,
    state: Option<&str>,
) -> anyhow::Result<Vec<RunSummary>> {
    let tags = HashMap::from([(TAG_FN.to_owned(), function.to_owned())]);
    let mut seen = BTreeSet::new();
    let mut runs = Vec::new();
    let mut cursor = None;
    loop {
        let page = source
            .search(&SearchQuery {
                state: state.map(str::to_owned),
                tags: tags.clone(),
                limit: Some(SEARCH_PAGE),
                cursor: cursor.clone(),
            })
            .await?;
        for p in &page.promises {
            let is_child = p.tags.contains_key(TAG_PARENT) || is_journal_descendant(&p.id, &seen);
            seen.insert(p.id.clone());
            if !is_child {
                runs.push(RunSummary::of(p));
            }
        }
        match page.cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(runs)
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| ms.to_string())
}

fn render_table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let line = |cells: Vec<&str>| -> String {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i + 1 == cells.len() {
                out.push_str(cell);
            } else {
                out.push_str(&format!("{cell:<width$}  ", width = widths[i]));
            }
        }
        out.trim_end().to_owned()
    };
    let mut out = line(header.to_vec());
    out.push('\n');
    for row in rows {
        out.push_str(&line(row.iter().map(String::as_str).collect()));
        out.push('\n');
    }
    out
}

pub fn format_journal(journal: &Journal) -> String {
    let root = &journal.root;
    let mut out = format!(
        "run {}\nfunction {}\nstate {}\nlayout {}\n\n",
        root.id,
        root.function.as_deref().unwrap_or("-"),
        root.state,
        journal.layout.map(|s| s.as_str()).unwrap_or("-"),
    );

    let mut rows: Vec<Vec<String>> = journal
        .entries
        .iter()
        .map(|e| {
            vec![
                e.seq.to_string(),
                e.id.clone(),
                e.kind.to_string(),
                e.identity.clone().unwrap_or_else(|| "-".to_owned()),
                e.state.clone(),
                e.value.as_str().to_owned(),
            ]
        })
        .collect();
    rows.extend(journal.versions.iter().map(|m| {
        vec![
            "-".to_owned(),
            m.id.clone(),
            "version".to_owned(),
            m.change_id.clone(),
            m.state.clone(),
            m.value.as_str().to_owned(),
        ]
    }));
    rows.extend(journal.inflight.iter().map(|m| {
        vec![
            "-".to_owned(),
            m.id.clone(),
            "inflight".to_owned(),
            m.index.to_string(),
            m.state.clone(),
            String::new(),
        ]
    }));

    out.push_str(&render_table(
        &["SEQ", "CHILD", "KIND", "IDENTITY", "STATE", "VALUE"],
        &rows,
    ));
    out
}

pub fn format_inspection(inspection: &RunInspection) -> String {
    let root = &inspection.root;
    let reason = &inspection.reason;
    let mut out = format!(
        "run {}\nfunction {}\nstate {}\nobservedAt {}\nreason {}\nauthority {}\naction {}\n{}\n",
        root.id,
        root.function.as_deref().unwrap_or("-"),
        root.state,
        inspection.observed_at,
        reason.kind,
        reason.authority,
        reason.action,
        reason.detail,
    );
    if let Some(outcome) = &reason.outcome {
        out.push_str(&format!("outcome {outcome}\n"));
    }
    if let Some(timer_id) = &reason.timer_id {
        out.push_str(&format!("timer {timer_id}\n"));
    }
    if let Some(due_at) = reason.due_at {
        out.push_str(&format!("dueAt {due_at}\n"));
    }
    if let Some(wait_id) = &reason.wait_id {
        out.push_str(&format!("wait {wait_id}\n"));
    }
    if !reason.wait_ids.is_empty() {
        out.push_str(&format!("waits {}\n", reason.wait_ids.join(", ")));
    }
    if let Some(child_id) = &reason.child_id {
        out.push_str(&format!("child {child_id}\n"));
    }
    if let Some(marker_id) = &reason.marker_id {
        out.push_str(&format!("marker {marker_id}\n"));
    }
    if let Some(task_state) = &inspection.observations.task_state {
        out.push_str(&format!("task {task_state}\n"));
    }
    if !inspection.missing_evidence.is_empty() {
        out.push_str(&format!(
            "missing evidence: {}\n",
            inspection.missing_evidence.join(", ")
        ));
    }
    if inspection.truncated {
        out.push_str("truncated true\n");
    }
    out
}

pub fn format_runs(runs: &[RunSummary]) -> String {
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|r| {
            vec![
                r.id.clone(),
                r.function.clone().unwrap_or_else(|| "-".to_owned()),
                r.state.clone(),
                iso(r.created_at),
                r.value.as_str().to_owned(),
            ]
        })
        .collect();
    render_table(&["RUN", "FUNCTION", "STATE", "CREATED", "VALUE"], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::TAG_TIMER;
    use crate::protocol::Value;
    use crate::store::{OriginState, StoredPromise};
    use std::sync::Mutex;

    struct Fake {
        promises: Vec<Promise>,
        gets: Mutex<Vec<String>>,
        page: usize,
    }

    impl Fake {
        fn new(promises: Vec<Promise>) -> Self {
            Fake {
                promises,
                gets: Mutex::new(Vec::new()),
                page: 1000,
            }
        }
    }

    impl PromiseSource for Fake {
        async fn get(&self, id: &str) -> anyhow::Result<Option<Promise>> {
            self.gets.lock().unwrap().push(id.to_owned());
            Ok(self.promises.iter().find(|p| p.id == id).cloned())
        }

        async fn search(&self, q: &SearchQuery) -> anyhow::Result<SearchPage> {
            let mut hits: Vec<Promise> = self
                .promises
                .iter()
                .filter(|p| q.state.as_deref().map(|s| p.state == s).unwrap_or(true))
                .filter(|p| q.tags.iter().all(|(k, v)| p.tags.get(k) == Some(v)))
                .filter(|p| {
                    q.cursor
                        .as_deref()
                        .map(|c| p.id.as_str() > c)
                        .unwrap_or(true)
                })
                .cloned()
                .collect();
            hits.sort_by(|a, b| a.id.cmp(&b.id));
            let limit = (q.limit.unwrap_or(100) as usize).min(self.page);
            let more = hits.len() > limit;
            hits.truncate(limit);
            let cursor = if more {
                hits.last().map(|p| p.id.clone())
            } else {
                None
            };
            Ok(SearchPage {
                promises: hits,
                cursor,
            })
        }
    }

    fn promise(id: &str, state: &str, tags: &[(&str, &str)], data: Option<&str>) -> Promise {
        Promise {
            id: id.to_owned(),
            state: state.to_owned(),
            param: Value::default(),
            value: Value {
                headers: None,
                data: data.map(|d| base64::engine::general_purpose::STANDARD.encode(d)),
            },
            tags: tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            timeout_at: 2_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        }
    }

    fn stored(id: &str, state: &str, tags: &[(&str, &str)], data: Option<&str>) -> StoredPromise {
        StoredPromise {
            id: id.to_owned(),
            state: state.to_owned(),
            param: Value::default(),
            value: Value {
                headers: None,
                data: data.map(|d| base64::engine::general_purpose::STANDARD.encode(d)),
            },
            tags: tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            timeout_at: 2_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        }
    }

    fn state_with(promises: Vec<StoredPromise>) -> OriginState {
        let mut state = OriginState::new("inspect-test");
        for promise in promises {
            state.promises.insert(promise.id.clone(), promise);
        }
        state
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn missing_root_is_none() {
        let fake = Fake::new(vec![]);
        assert!(block_on(walk(&fake, "run")).unwrap().is_none());
    }

    #[test]
    fn walks_slash_layout_and_stops_at_first_gap() {
        let fake = Fake::new(vec![
            promise("run", "pending", &[(TAG_FN, "wf")], None),
            promise("run/0", "resolved", &[(TAG_FN, "charge")], Some("42")),
            promise("run/1", "resolved", &[(TAG_TIMER, "true")], None),
            promise("run/3", "resolved", &[(TAG_FN, "late")], None),
        ]);
        let j = block_on(walk(&fake, "run")).unwrap().unwrap();
        assert_eq!(j.layout, Some(Separator::Slash));
        assert_eq!(j.entries.len(), 2);
        assert_eq!(j.entries[0].kind, EntryKind::Call);
        assert_eq!(j.entries[0].identity.as_deref(), Some("charge"));
        assert_eq!(j.entries[0].value.as_str(), "42");
        assert_eq!(j.entries[1].kind, EntryKind::Sleep);
    }

    #[test]
    fn walks_dot_layout_with_detached_form() {
        let fake = Fake::new(vec![
            promise("run", "pending", &[(TAG_FN, "wf")], None),
            promise("run.0", "resolved", &[(TAG_FN, "a")], None),
            promise("run.d1", "pending", &[(TAG_FN, "b")], None),
            promise("run.2", "pending", &[(TAG_FN, "durable-nats:now")], None),
        ]);
        let j = block_on(walk(&fake, "run")).unwrap().unwrap();
        assert_eq!(j.layout, Some(Separator::Dot));
        let kinds: Vec<EntryKind> = j.entries.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![EntryKind::Call, EntryKind::Detached, EntryKind::Now]
        );
    }

    #[test]
    fn once_layout_is_known_other_separator_is_not_probed() {
        let fake = Fake::new(vec![
            promise("run", "pending", &[(TAG_FN, "wf")], None),
            promise("run/0", "resolved", &[(TAG_FN, "a")], None),
        ]);
        block_on(walk(&fake, "run")).unwrap();
        let gets = fake.gets.lock().unwrap();
        assert!(!gets.contains(&"run.1".to_owned()));
        assert!(gets.contains(&"run/d1".to_owned()));
    }

    #[test]
    fn collects_version_and_inflight_markers_for_both_separators() {
        let fake = Fake::new(vec![
            promise("run", "pending", &[(TAG_FN, "wf")], None),
            promise(
                "run/version/fraud",
                "resolved",
                &[(TAG_VERSION, "fraud")],
                Some("1"),
            ),
            promise(
                "run/version/zeta",
                "resolved",
                &[(TAG_VERSION, "zeta")],
                Some("0"),
            ),
            promise(
                "run/inflight/1",
                "pending",
                &[(TAG_MARKER, "inflight")],
                None,
            ),
            promise(
                "run/inflight/0",
                "resolved",
                &[(TAG_MARKER, "inflight")],
                None,
            ),
            promise(
                "run.inflight.2",
                "pending",
                &[(TAG_MARKER, "inflight")],
                None,
            ),
            promise("run/zzz", "pending", &[], None),
            promise("run2", "pending", &[], None),
        ]);
        let j = block_on(walk(&fake, "run")).unwrap().unwrap();
        let changes: Vec<&str> = j.versions.iter().map(|m| m.change_id.as_str()).collect();
        assert_eq!(changes, vec!["fraud", "zeta"]);
        assert_eq!(j.versions[0].value.as_str(), "1");
        let idx: Vec<u32> = j.inflight.iter().map(|m| m.index).collect();
        assert_eq!(idx, vec![0, 1, 2]);
    }

    #[test]
    fn prefix_scan_pages_through_cursors() {
        let mut ps = vec![promise("run", "pending", &[], None)];
        for n in 0..5 {
            ps.push(promise(
                &format!("run/version/c{n}"),
                "resolved",
                &[],
                Some("1"),
            ));
        }
        let mut fake = Fake::new(ps);
        fake.page = 2;
        let j = block_on(walk(&fake, "run")).unwrap().unwrap();
        assert_eq!(j.versions.len(), 5);
    }

    #[test]
    fn summary_marks_error_header_and_truncates() {
        let mut p = promise("x", "rejected", &[], Some(&"y".repeat(100)));
        p.value.headers = Some(HashMap::from([(
            ERROR_HEADER.to_owned(),
            "interrupted".to_owned(),
        )]));
        let s = ValueSummary::of(&p);
        assert!(s.as_str().starts_with("[interrupted] yyy"));
        assert!(s.as_str().ends_with("..."));
        assert!(s.as_str().chars().count() <= SUMMARY_WIDTH + "[interrupted] ".len());
    }

    #[test]
    fn summary_of_pending_is_empty_and_of_raw_data_falls_back() {
        assert_eq!(
            ValueSummary::of(&promise("x", "pending", &[], Some("1"))).as_str(),
            ""
        );
        let mut p = promise("x", "resolved", &[], None);
        p.value.data = Some("not base64 !!".to_owned());
        assert_eq!(ValueSummary::of(&p).as_str(), "not base64 !!");
    }

    #[test]
    fn runs_exclude_children_and_paginate() {
        let mut ps = Vec::new();
        for n in 0..3 {
            ps.push(promise(
                &format!("order-{n}"),
                "pending",
                &[(TAG_FN, "checkout")],
                None,
            ));
        }
        ps.push(promise(
            "order-1/0",
            "pending",
            &[(TAG_FN, "checkout")],
            None,
        ));
        ps.push(promise(
            "order-2.d0",
            "pending",
            &[(TAG_FN, "checkout")],
            None,
        ));
        ps.push(promise(
            "tagged",
            "pending",
            &[(TAG_FN, "checkout"), (TAG_PARENT, "order-0")],
            None,
        ));
        ps.push(promise("other", "pending", &[(TAG_FN, "refund")], None));
        let mut fake = Fake::new(ps);
        fake.page = 2;
        let runs = block_on(list_runs(&fake, "checkout", None)).unwrap();
        let ids: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["order-0", "order-1", "order-2"]);
    }

    #[test]
    fn runs_filter_by_state() {
        let fake = Fake::new(vec![
            promise("a", "pending", &[(TAG_FN, "f")], None),
            promise("b", "resolved", &[(TAG_FN, "f")], None),
        ]);
        let runs = block_on(list_runs(&fake, "f", Some("pending"))).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "a");
    }

    #[test]
    fn journal_table_has_header_and_aligned_rows() {
        let fake = Fake::new(vec![
            promise("run", "pending", &[(TAG_FN, "wf")], None),
            promise("run/0", "resolved", &[(TAG_FN, "charge")], Some("42")),
            promise("run/version/v", "resolved", &[], Some("1")),
        ]);
        let j = block_on(walk(&fake, "run")).unwrap().unwrap();
        let text = format_journal(&j);
        assert!(text.contains("run run\nfunction wf\nstate pending\nlayout /"));
        assert!(text.contains("SEQ  CHILD"));
        assert!(text.contains("0    run/0"));
        assert!(text.contains("charge    resolved  42"));
        assert!(text.contains("-    run/version/v  version"));
    }

    #[test]
    fn runs_table_lists_columns() {
        let runs = vec![RunSummary::of(&promise(
            "a",
            "pending",
            &[(TAG_FN, "f")],
            None,
        ))];
        let text = format_runs(&runs);
        assert!(text.starts_with("RUN  FUNCTION  STATE    CREATED"));
        assert!(text.contains("a    f         pending  1970-01-01T00:00:01Z"));
    }

    #[test]
    fn json_shape_uses_camel_case_keys() {
        let fake = Fake::new(vec![promise("run", "pending", &[(TAG_FN, "wf")], None)]);
        let j = block_on(walk(&fake, "run")).unwrap().unwrap();
        let v = serde_json::to_value(&j).unwrap();
        assert_eq!(v["root"]["createdAt"], 1_000);
        assert_eq!(v["layout"], serde_json::Value::Null);
        assert!(v["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn inspect_reports_timer_due_time() {
        let state = state_with(vec![
            stored("run", "pending", &[(TAG_FN, "wf")], None),
            stored("run/0", "pending", &[(TAG_TIMER, "true")], None),
        ]);
        let inspection = inspect_state(&state, "run", 1_500).unwrap();
        assert_eq!(inspection.reason.kind, ReasonKind::Timer);
        assert_eq!(inspection.reason.action, ReasonAction::WaitForTimer);
        assert_eq!(inspection.reason.authority, ReasonAuthority::Authoritative);
        assert_eq!(inspection.reason.timer_id.as_deref(), Some("run/0"));
        assert_eq!(inspection.reason.due_at, Some(2_000));
        assert_eq!(inspection.observed_at, 1_500);
    }

    #[test]
    fn inspect_reports_approval_from_retained_callback_without_a_journal_child() {
        let mut state = state_with(vec![
            stored(
                "run",
                "pending",
                &[(TAG_FN, "wf"), (TAG_TARGET, "nats://workers.orders")],
                None,
            ),
            stored("approval-7", "pending", &[(TAG_EXTERNAL, "true")], None),
        ]);
        state
            .callbacks
            .insert("approval-7".to_owned(), vec!["run".to_owned()]);

        let inspection = inspect_state(&state, "run", 1_500).unwrap();
        assert_eq!(inspection.reason.kind, ReasonKind::Approval);
        assert_eq!(inspection.reason.action, ReasonAction::SettleApproval);
        assert_eq!(inspection.reason.wait_id.as_deref(), Some("approval-7"));
        assert_eq!(inspection.reason.wait_ids, vec!["approval-7"]);
        assert!(inspection.observations.children.is_empty());
    }

    #[test]
    fn inspect_reports_nested_inflight_charge_as_interrupted_unknown() {
        let state = state_with(vec![
            stored("run", "pending", &[(TAG_FN, "wf")], None),
            stored("run/0", "pending", &[(TAG_FN, "charge")], None),
            stored(
                "run/0/inflight/0",
                "pending",
                &[(TAG_MARKER, MARKER_INFLIGHT)],
                None,
            ),
        ]);
        let inspection = inspect_state(&state, "run", 1_500).unwrap();
        assert_eq!(inspection.reason.kind, ReasonKind::Interrupted);
        assert_eq!(inspection.reason.action, ReasonAction::ReconcileEffect);
        assert_eq!(inspection.reason.authority, ReasonAuthority::Unknown);
        assert_eq!(inspection.reason.child_id.as_deref(), Some("run/0"));
        assert_eq!(
            inspection.reason.marker_id.as_deref(),
            Some("run/0/inflight/0")
        );
    }

    #[test]
    fn inspect_reports_rejected_interrupted_child() {
        let mut child = stored("run/0", "rejected", &[(TAG_FN, "charge")], None);
        child.value.headers = Some(HashMap::from([(
            ERROR_HEADER.to_owned(),
            "interrupted".to_owned(),
        )]));
        let state = state_with(vec![
            stored("run", "pending", &[(TAG_FN, "wf")], None),
            child,
        ]);
        let inspection = inspect_state(&state, "run", 1_500).unwrap();
        assert_eq!(inspection.reason.kind, ReasonKind::Interrupted);
        assert_eq!(inspection.reason.child_id.as_deref(), Some("run/0"));
        assert_eq!(inspection.reason.function.as_deref(), Some("charge"));
    }

    #[test]
    fn inspect_reports_terminal_outcome() {
        let state = state_with(vec![stored(
            "run",
            "resolved",
            &[(TAG_FN, "wf")],
            Some("done"),
        )]);
        let inspection = inspect_state(&state, "run", 1_500).unwrap();
        assert_eq!(inspection.reason.kind, ReasonKind::Terminal);
        assert_eq!(inspection.reason.action, ReasonAction::None);
        assert_eq!(inspection.reason.outcome.as_deref(), Some("resolved"));
        assert_eq!(inspection.root.state, "resolved");
    }

    #[test]
    fn inspect_missing_registration_is_explicit_unknown() {
        let mut state = state_with(vec![stored(
            "run",
            "pending",
            &[(TAG_FN, "wf"), (TAG_TARGET, "nats://workers.orders")],
            None,
        )]);
        state.tasks.insert(
            "run".to_owned(),
            crate::store::StoredTask {
                id: "run".to_owned(),
                state: "pending".to_owned(),
                version: 0,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
                parked: None,
            },
        );
        let inspection = inspect_state(&state, "run", 1_500).unwrap();
        assert_eq!(inspection.reason.kind, ReasonKind::Unknown);
        assert_eq!(inspection.reason.action, ReasonAction::CheckWorkers);
        assert_eq!(inspection.reason.authority, ReasonAuthority::Unknown);
        assert_eq!(
            inspection.observations.task_state.as_deref(),
            Some("pending")
        );
        assert!(inspection
            .missing_evidence
            .iter()
            .any(|item| item == "worker registration and capacity"));
    }

    #[test]
    fn inspect_json_is_camel_case() {
        let state = state_with(vec![stored("run", "pending", &[(TAG_FN, "wf")], None)]);
        let inspection = inspect_state(&state, "run", 1_500).unwrap();
        let value = serde_json::to_value(&inspection).unwrap();
        assert_eq!(value["observedAt"], 1_500);
        assert_eq!(value["reason"]["kind"], "unknown");
        assert!(value["missingEvidence"].is_array());
        assert!(value["observations"]["children"].is_array());
    }
}
