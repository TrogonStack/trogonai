//! Retention for settled runs.
//!
//! Every origin keeps one state document, so settled work that stays in it
//! forever eventually exceeds the payload limit. This module evicts a settled
//! root run and its settled descendants once the retention window has passed
//! and leaves a compact [`SettledReceipt`] so a repeated request for the same
//! ID still gets the original outcome.
//!
//! Receipts are bounded by count and age. A receipt keeps the settled value
//! only while it fits the per-receipt byte budget. A repeated request for a
//! receipt whose value was dropped answers `410` instead of an outcome with a
//! missing value.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::constants::{TAG_EXTERNAL, TAG_PARENT, TAG_SCOPE, TAG_TARGET};
use crate::protocol::{Promise, Value};
use crate::store::{OriginState, StoredPromise};

/// How long a settled root run stays in origin state.
pub const DEFAULT_SETTLED_RUN_RETENTION_MS: i64 = 300_000;
/// How long a receipt answers repeated requests.
pub const DEFAULT_RECEIPT_TTL_MS: i64 = 86_400_000;
/// Most receipts one origin keeps.
pub const DEFAULT_MAX_RECEIPTS: usize = 512;
/// Largest serialized tags and value a receipt keeps.
pub const DEFAULT_MAX_RECEIPT_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Zero disables eviction. Existing receipts keep answering.
    pub window_ms: i64,
    /// Zero keeps receipts until the count cap drops them.
    pub receipt_ttl_ms: i64,
    pub max_receipts: usize,
    pub max_receipt_bytes: usize,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            window_ms: DEFAULT_SETTLED_RUN_RETENTION_MS,
            receipt_ttl_ms: DEFAULT_RECEIPT_TTL_MS,
            max_receipts: DEFAULT_MAX_RECEIPTS,
            max_receipt_bytes: DEFAULT_MAX_RECEIPT_BYTES,
        }
    }
}

static POLICY: OnceLock<RetentionPolicy> = OnceLock::new();

/// Installs the process-wide policy. Returns false when one is already set.
pub fn configure(policy: RetentionPolicy) -> bool {
    POLICY.set(policy).is_ok()
}

/// The installed policy. Until [`configure`] runs, eviction is off, so library
/// users and tests never evict silently. The serving commands install the
/// default window from their flags.
pub fn policy() -> RetentionPolicy {
    POLICY.get().copied().unwrap_or(RetentionPolicy {
        window_ms: 0,
        ..RetentionPolicy::default()
    })
}

/// What an origin remembers about an evicted root run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettledReceipt {
    pub state: String,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
    #[serde(rename = "settledAt")]
    pub settled_at: i64,
    #[serde(default, rename = "evictedAt", skip_serializing_if = "Option::is_none")]
    pub evicted_at: Option<i64>,
    #[serde(
        rename = "settlementSeq",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub settlement_seq: Option<u64>,
    /// Present only when tags and value fit the receipt budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ReceiptOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptOutcome {
    pub tags: HashMap<String, String>,
    pub value: Value,
}

impl SettledReceipt {
    fn of(promise: &StoredPromise, max_bytes: usize, now: i64) -> Self {
        let outcome = ReceiptOutcome {
            tags: promise.tags.clone(),
            value: promise.value.clone(),
        };
        let fits = serde_json::to_vec(&outcome).is_ok_and(|bytes| bytes.len() <= max_bytes);
        Self {
            state: promise.state.clone(),
            created_at: promise.created_at,
            timeout_at: promise.timeout_at,
            settled_at: promise.settled_at.unwrap_or(promise.created_at),
            evicted_at: Some(now),
            settlement_seq: promise.settlement_seq,
            outcome: fits.then_some(outcome),
        }
    }

    /// The original outcome, with the param dropped, when it was retained.
    pub fn to_promise(&self, id: &str) -> Option<Promise> {
        let outcome = self.outcome.as_ref()?;
        Some(Promise {
            id: id.to_owned(),
            state: self.state.clone(),
            param: Value::default(),
            value: outcome.value.clone(),
            tags: outcome.tags.clone(),
            timeout_at: self.timeout_at,
            created_at: self.created_at,
            settled_at: Some(self.settled_at),
            settlement_seq: self.settlement_seq,
        })
    }
}

/// Answers `kind` for an evicted run: the original promise when the receipt
/// kept it, otherwise `410`. None when `id` has no receipt.
pub fn receipt_response(
    state: &OriginState,
    kind: &str,
    corr_id: &str,
    id: &str,
) -> Option<Vec<u8>> {
    Some(match receipt_promise(state, id)? {
        Ok(promise) => {
            crate::protocol::response(kind, corr_id, 200, serde_json::json!({"promise": promise}))
        }
        Err(gone) => crate::protocol::response(kind, corr_id, 410, gone),
    })
}

/// The evicted promise `id`, or the `410` message when its value was dropped.
fn receipt_promise(state: &OriginState, id: &str) -> Option<Result<Promise, String>> {
    let receipt = state.receipts.get(id)?;
    Some(receipt.to_promise(id).ok_or_else(|| {
        format!(
            "already settled: promise {id} is {} and its value is no longer retained",
            receipt.state
        )
    }))
}

/// What every path that creates promises must answer instead of creating `id`,
/// because it or its owning run was evicted: the original promise, or the
/// `410` message. None lets the create proceed.
pub fn evicted_create(
    state: &OriginState,
    id: &str,
    tags: &HashMap<String, String>,
) -> Option<Result<Promise, String>> {
    if state.promises.contains_key(id) {
        return None;
    }
    receipt_promise(state, id).or_else(|| {
        evicted_owner(state, id, tags).map(|root| {
            Err(format!(
                "already settled: promise {id} belongs to run {root}, which settled and was evicted"
            ))
        })
    })
}

fn parent_of(promise: &StoredPromise) -> Option<&str> {
    promise
        .tags
        .get(TAG_PARENT)
        .map(String::as_str)
        .filter(|parent| !parent.is_empty() && *parent != promise.id)
}

/// A workflow run: it has a target and is neither a timer nor external.
fn is_run(promise: &StoredPromise) -> bool {
    promise.has_target()
        && !promise.is_timer()
        && promise.tags.get(TAG_EXTERNAL).map(String::as_str) != Some("true")
        && promise.tags.get(TAG_SCOPE).map(String::as_str) != Some("global")
}

fn is_root(promise: &StoredPromise) -> bool {
    is_run(promise) && parent_of(promise).is_none()
}

/// Probe only lengths present in the index. Hashing every separator prefix
/// of a long ID can cost quadratic work even when there are only two roots.
fn journal_prefixes<'a>(
    id: &'a str,
    lengths: &'a BTreeSet<usize>,
) -> impl Iterator<Item = &'a str> {
    lengths.range(..id.len()).rev().filter_map(move |&end| {
        (end > 0 && matches!(id.as_bytes()[end], b'/' | b'.')).then(|| &id[..end])
    })
}

fn is_journal_prefixed(id: &str, root: &str) -> bool {
    id.strip_prefix(root)
        .is_some_and(|rest| rest.starts_with(['/', '.']))
}

/// Maps every promise to the run it belongs to: the top of its parent chain,
/// or, when that top is not a root, the longest root whose ID prefixes it.
/// Chains are followed to the end, because stopping early would name the wrong
/// owner and let the real one be evicted.
fn owners(state: &OriginState) -> HashMap<&str, &str> {
    let lengths = state
        .promises
        .values()
        .filter(|p| is_root(p))
        .map(|p| p.id.len())
        .collect();
    let mut owners: HashMap<&str, &str> = HashMap::with_capacity(state.promises.len());
    for promise in state.promises.values() {
        let mut path: Vec<&str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut current = promise;
        let owner = loop {
            if let Some(owner) = owners.get(current.id.as_str()) {
                break *owner;
            }
            path.push(&current.id);
            seen.insert(&current.id);
            match parent_of(current).and_then(|parent| state.promises.get(parent)) {
                Some(parent) if !seen.contains(parent.id.as_str()) => current = parent,
                _ if is_root(current) => break current.id.as_str(),
                _ => {
                    break journal_prefixes(&current.id, &lengths)
                        .find_map(|prefix| state.promises.get(prefix).filter(|p| is_root(p)))
                        .map_or(current.id.as_str(), |root| root.id.as_str())
                }
            }
        };
        owners.extend(path.into_iter().map(|id| (id, owner)));
    }
    owners
}

/// What the write being made settled or named. Those runs stay, so a request
/// never evicts what it is working on.
#[derive(Debug, Clone)]
pub(crate) struct Protected {
    /// Settlements newer than this sequence were made by the request.
    after_seq: u64,
    /// IDs named by the request, including nested task actions.
    named: HashSet<String>,
}

impl Protected {
    pub(crate) fn capture(state: &OriginState, data: &str) -> Self {
        let mut protected = Self::from_request(state.last_settlement_seq, data);
        // Acquiring a task consumes its buffered resumes. Protect these
        // references during this save even when they disappear on dispatch.
        let resumes: Vec<_> = protected
            .named
            .iter()
            .filter_map(|id| state.tasks.get(id))
            .flat_map(|task| task.resumes.iter().cloned())
            .collect();
        protected.named.extend(resumes);
        protected
    }

    fn from_request(after_seq: u64, data: &str) -> Self {
        fn collect(value: serde_json::Value, into: &mut HashSet<String>) {
            match value {
                serde_json::Value::Array(items) => {
                    items.into_iter().for_each(|item| collect(item, into))
                }
                serde_json::Value::Object(fields) => {
                    for (key, item) in fields {
                        match key.as_str() {
                            "id"
                            | "taskId"
                            | "awaited"
                            | "awaiter"
                            | "runId"
                            | "archivedRun"
                            | TAG_PARENT
                            | crate::constants::TAG_BRANCH => {
                                if let serde_json::Value::String(id) = item {
                                    into.insert(id);
                                }
                            }
                            "action" | "actions" | "tasks" | "data" | "tags" => collect(item, into),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        let mut named = HashSet::new();
        if let Ok(value) = serde_json::from_str(data) {
            collect(value, &mut named);
        }
        Self { after_seq, named }
    }

    fn covers(&self, promise: &StoredPromise) -> bool {
        promise.settlement_seq.is_some_and(|s| s > self.after_seq)
            || self.named.contains(&promise.id)
    }
}

/// Asks [`prune`] to make room because a write did not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    /// Serialized bytes the state must shed.
    pub free_bytes: usize,
}

/// Evicts settled root runs older than the window, drops expired receipts,
/// and enforces the receipt cap. Under `pressure` it also evicts the oldest
/// settled runs inside the window, and then the oldest receipts, only until
/// `free_bytes` are shed. Returns how many runs it evicted.
pub(crate) fn prune(
    state: &mut OriginState,
    now: i64,
    policy: &RetentionPolicy,
    protected: &Protected,
    pressure: Option<Pressure>,
) -> usize {
    maintain_receipts(state, now, policy);
    if policy.window_ms <= 0 {
        return 0;
    }
    let evicted = evict_settled_runs(state, now, policy, protected, pressure);
    if evicted > 0 {
        cap_receipts(state, policy.max_receipts);
    }
    evicted
}

/// Apply both limits before dispatch, even on reads and after an operator
/// disables further run eviction or lowers the count limit.
pub(crate) fn maintain_receipts(state: &mut OriginState, now: i64, policy: &RetentionPolicy) {
    if policy.receipt_ttl_ms > 0 {
        state.receipts.retain(|_, receipt| {
            now.saturating_sub(receipt.evicted_at.unwrap_or(receipt.settled_at))
                <= policy.receipt_ttl_ms
        });
    }
    cap_receipts(state, policy.max_receipts);
}

fn cap_receipts(state: &mut OriginState, cap: usize) {
    if state.receipts.len() <= cap {
        return;
    }
    let mut order: Vec<(u64, i64, String)> = state
        .receipts
        .iter()
        .map(|(id, r)| (r.settlement_seq.unwrap_or(0), r.settled_at, id.clone()))
        .collect();
    order.sort();
    let surplus = state.receipts.len() - cap;
    for (_, _, id) in order.into_iter().take(surplus) {
        state.receipts.remove(&id);
    }
}

fn serialized_len<T: Serialize>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

fn evict_settled_runs(
    state: &mut OriginState,
    now: i64,
    policy: &RetentionPolicy,
    protected: &Protected,
    pressure: Option<Pressure>,
) -> usize {
    let cutoff = now.saturating_sub(policy.window_ms);
    let mut families: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut blocked: HashSet<&str> = HashSet::new();
    let owners = owners(state);
    for promise in state.promises.values() {
        let id = promise.id.as_str();
        let root = owners[id];
        families.entry(root).or_default().push(id);
        if promise.is_pending()
            || protected.covers(promise)
            || promise.tags.contains_key(crate::constants::TAG_ARCHIVE)
        {
            blocked.insert(root);
        }
        if root == id {
            continue;
        }
        // A family member that is not a workflow run, such as an approval or
        // a callback promise, has no receipt of its own. Keep the family.
        //
        // A repeated create under an evicted run is refused by finding the
        // root in its parent ID. Keep a family whose members that would miss.
        if !is_run(promise) || !is_journal_prefixed(id, root) {
            blocked.insert(root);
        }
    }
    let mut watched: HashSet<&str> = state
        .callbacks
        .iter()
        .flat_map(|(awaited, awaiters)| {
            std::iter::once(awaited.as_str()).chain(awaiters.iter().map(String::as_str))
        })
        .chain(state.listeners.keys().map(String::as_str))
        .collect();
    for task in state.tasks.values().filter(|t| t.state != "fulfilled") {
        watched.extend(task.resumes.iter().map(String::as_str));
    }
    for inbox in state.inboxes.values().filter(|i| i.state != "terminal") {
        watched.extend(inbox.waiters.iter().map(|w| w.task_id.as_str()));
        if let Some(task) = inbox.generation_task.as_deref() {
            watched.insert(task);
        }
    }

    // (settled_at, seq, root, members) for every family that may go.
    let mut candidates: Vec<(i64, u64, String, Vec<String>)> = Vec::new();
    for (root_id, members) in &families {
        let Some(root) = state.promises.get(*root_id) else {
            continue;
        };
        if !is_root(root) || root.is_pending() || blocked.contains(root_id) {
            continue;
        }
        let settled_at = root.settled_at.unwrap_or(root.created_at);
        if pressure.is_none() && settled_at > cutoff {
            continue;
        }
        let busy = members.iter().any(|id| {
            state.cancellations.contains_key(*id)
                || state.compensations.contains_key(*id)
                || watched.contains(id)
                // Keep the family if a fresh offer and its acquisition
                // would no longer fit in the wire version.
                || state.tasks.get(*id).is_some_and(|t| {
                    t.state != "fulfilled" || t.version >= i32::MAX - 1
                })
        });
        if busy {
            continue;
        }
        candidates.push((
            settled_at,
            root.settlement_seq.unwrap_or(0),
            (*root_id).to_owned(),
            members.iter().map(|id| (*id).to_owned()).collect(),
        ));
    }
    candidates.sort();

    let mut evicted = 0;
    let mut freed: usize = 0;
    for (settled_at, _, root_id, members) in candidates {
        if settled_at > cutoff {
            // Inside the window: only pressure may take it, and only while
            // the state still has to shrink.
            match pressure {
                Some(p) if freed < p.free_bytes => {}
                _ => continue,
            }
        }
        let Some(root) = state.promises.get(&root_id) else {
            continue;
        };
        let receipt = SettledReceipt::of(root, policy.max_receipt_bytes, now);
        if pressure.is_some() {
            let bytes: usize = members
                .iter()
                .map(|id| {
                    state.promises.get(id).map_or(0, serialized_len)
                        + state.tasks.get(id).map_or(0, serialized_len)
                        + id.len()
                })
                .sum();
            freed += bytes.saturating_sub(serialized_len(&receipt) + root_id.len());
        }
        state.receipts.insert(root_id, receipt);
        for id in members {
            state.promises.remove(&id);
            if let Some(task) = state.tasks.remove(&id) {
                state.task_version_floor = state.task_version_floor.max(task.version + 1);
            }
            state.task_acquired_at.remove(&id);
        }
        evicted += 1;
    }

    // Receipts go last, oldest first, and only as far as the shortfall.
    if let Some(p) = pressure {
        if freed < p.free_bytes {
            let mut order: Vec<(u64, i64, String)> = state
                .receipts
                .iter()
                .map(|(id, r)| (r.settlement_seq.unwrap_or(0), r.settled_at, id.clone()))
                .collect();
            order.sort();
            for (_, _, id) in order {
                if freed >= p.free_bytes {
                    break;
                }
                if let Some(r) = state.receipts.remove(&id) {
                    freed += serialized_len(&r) + id.len();
                }
            }
        }
    }
    evicted
}

/// The run that owns a create for `id` and has already been evicted, when the
/// create carries a parent tag or lives under a journal prefix.
pub fn evicted_owner<'a>(
    state: &'a OriginState,
    id: &str,
    tags: &HashMap<String, String>,
) -> Option<&'a str> {
    let parent = tags
        .get(TAG_PARENT)
        .map(String::as_str)
        .filter(|p| !p.is_empty() && *p != id);
    let has_target = tags.get(TAG_TARGET).is_some_and(|t| !t.is_empty());
    let start = match (parent, has_target) {
        (Some(p), _) => p,
        (None, false) => id,
        (None, true) => return None,
    };
    let receipt_key = |candidate: &str| {
        state
            .receipts
            .get_key_value(candidate)
            .map(|(key, _)| key.as_str())
    };
    if parent.is_some() {
        if let Some(key) = receipt_key(start) {
            return Some(key);
        }
    }
    if state.receipts.is_empty() || state.promises.contains_key(start) {
        return None;
    }
    let lengths = state.receipts.keys().map(String::len).collect();
    let owner = journal_prefixes(start, &lengths).find_map(receipt_key)?;
    // An explicit parent that vanished with its run cannot be reassigned
    // to a live root just because its ID shares a longer prefix.
    if parent.is_some() {
        return Some(owner);
    }
    // An unparented journal entry follows the longest root prefix.
    if state
        .promises
        .values()
        .any(|p| p.id.len() > owner.len() && is_root(p) && is_journal_prefixed(start, &p.id))
    {
        return None;
    }
    Some(owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoredTask;

    const TARGET: &str = "nats://workers";

    fn tags(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn value(data: &str) -> Value {
        Value {
            headers: None,
            data: Some(data.to_owned()),
        }
    }

    fn insert(
        state: &mut OriginState,
        id: &str,
        parent: Option<&str>,
        settled_at: Option<i64>,
        data: &str,
    ) {
        let mut t = tags(&[(TAG_TARGET_KEY, TARGET)]);
        if let Some(parent) = parent {
            t.insert(TAG_PARENT.to_owned(), parent.to_owned());
        }
        let seq = settled_at.map(|_| state.next_settlement_seq());
        state.promises.insert(
            id.to_owned(),
            StoredPromise {
                id: id.to_owned(),
                state: if settled_at.is_some() {
                    "resolved"
                } else {
                    "pending"
                }
                .to_owned(),
                param: value("param"),
                value: if settled_at.is_some() {
                    value(data)
                } else {
                    Value::default()
                },
                tags: t,
                timeout_at: i64::MAX / 2,
                created_at: 0,
                settled_at,
                settlement_seq: seq,
            },
        );
        let mut task = StoredTask::pending(id.to_owned(), None);
        if settled_at.is_some() {
            task.state = "fulfilled".to_owned();
        }
        state.tasks.insert(id.to_owned(), task);
    }

    const TAG_TARGET_KEY: &str = crate::constants::TAG_TARGET;

    fn squeeze(free_bytes: usize) -> Pressure {
        Pressure { free_bytes }
    }

    fn idle() -> Protected {
        Protected::from_request(u64::MAX, "null")
    }

    fn policy() -> RetentionPolicy {
        RetentionPolicy {
            window_ms: 1_000,
            receipt_ttl_ms: 10_000,
            max_receipts: 3,
            max_receipt_bytes: 512,
        }
    }

    #[test]
    fn run_inside_the_window_stays() {
        let mut state = OriginState::new("o");
        insert(&mut state, "r", None, Some(500), "v");
        assert_eq!(prune(&mut state, 1_000, &policy(), &idle(), None), 0);
        assert!(state.promises.contains_key("r"));
        assert!(state.receipts.is_empty());
    }

    #[test]
    fn run_past_the_window_leaves_a_receipt_and_loses_its_children() {
        let mut state = OriginState::new("o");
        insert(&mut state, "r", None, Some(100), "v");
        insert(&mut state, "r.1", Some("r"), Some(90), "c");
        insert(&mut state, "r.1.a", Some("r.1"), Some(80), "g");
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 1);
        assert!(state.promises.is_empty());
        assert!(state.tasks.is_empty());
        let receipt = state.receipts.get("r").expect("receipt");
        let promise = receipt.to_promise("r").expect("value retained");
        assert_eq!(promise.state, "resolved");
        assert_eq!(promise.value.data.as_deref(), Some("v"));
        assert!(promise.param.data.is_none());
    }

    #[test]
    fn a_pending_descendant_keeps_the_whole_family() {
        let mut state = OriginState::new("o");
        insert(&mut state, "r", None, Some(100), "v");
        insert(&mut state, "r.1", Some("r"), None, "");
        assert_eq!(
            prune(
                &mut state,
                5_000,
                &policy(),
                &idle(),
                Some(squeeze(1_000_000))
            ),
            0
        );
        assert_eq!(state.promises.len(), 2);
    }

    #[test]
    fn pressure_ignores_the_window_but_not_pending_work() {
        let mut state = OriginState::new("o");
        insert(&mut state, "done", None, Some(4_999), "v");
        state.promises.get_mut("done").unwrap().param = value(&"p".repeat(600));
        insert(&mut state, "open", None, None, "");
        assert_eq!(
            prune(&mut state, 5_000, &policy(), &idle(), Some(squeeze(1))),
            1
        );
        assert!(state.promises.contains_key("open"));
        assert!(state.receipts.contains_key("done"));
    }

    #[test]
    fn a_zero_window_disables_eviction() {
        let mut state = OriginState::new("o");
        insert(&mut state, "r", None, Some(1), "v");
        let off = RetentionPolicy {
            window_ms: 0,
            ..policy()
        };
        assert_eq!(
            prune(
                &mut state,
                1_000_000,
                &off,
                &idle(),
                Some(squeeze(1_000_000))
            ),
            0
        );
        assert!(state.promises.contains_key("r"));
    }

    #[test]
    fn runs_with_cancellation_or_watchers_are_kept() {
        let mut state = OriginState::new("o");
        insert(&mut state, "watched", None, Some(1), "v");
        insert(&mut state, "waiter", None, Some(1), "v");
        state
            .listeners
            .insert("watched".to_owned(), vec!["addr".to_owned()]);
        state
            .callbacks
            .insert("elsewhere".to_owned(), vec!["waiter".to_owned()]);
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 0);
    }

    #[test]
    fn external_promises_without_a_target_are_kept() {
        let mut state = OriginState::new("o");
        insert(&mut state, "p", None, Some(1), "v");
        state.promises.get_mut("p").unwrap().tags.clear();
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 0);
    }

    #[test]
    fn oversized_values_leave_a_receipt_without_an_outcome() {
        let mut state = OriginState::new("o");
        insert(&mut state, "big", None, Some(1), &"x".repeat(2_000));
        prune(&mut state, 5_000, &policy(), &idle(), None);
        let receipt = state.receipts.get("big").expect("receipt");
        assert!(receipt.outcome.is_none());
        let resp = receipt_response(&state, "promise.get", "c", "big").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        assert_eq!(v["head"]["status"], 410);
        assert!(v["data"].as_str().unwrap().contains("already settled"));
    }

    #[test]
    fn receipts_are_capped_oldest_first_and_expire() {
        let mut state = OriginState::new("o");
        for i in 0..6 {
            insert(&mut state, &format!("r{i}"), None, Some(10 + i), "v");
        }
        prune(&mut state, 5_000, &policy(), &idle(), None);
        let mut kept: Vec<_> = state.receipts.keys().cloned().collect();
        kept.sort();
        assert_eq!(kept, ["r3", "r4", "r5"]);
        prune(&mut state, 20_000, &policy(), &idle(), None);
        assert!(state.receipts.is_empty(), "past the receipt TTL");
    }

    #[test]
    fn lowered_cap_applies_without_expiry_or_new_evictions() {
        let mut state = OriginState::new("o");
        for i in 0..3 {
            insert(&mut state, &format!("r{i}"), None, Some(10 + i), "v");
        }
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 3);
        let lowered = RetentionPolicy {
            window_ms: 0,
            receipt_ttl_ms: 0,
            max_receipts: 1,
            ..policy()
        };
        assert_eq!(prune(&mut state, 5_001, &lowered, &idle(), None), 0);
        assert_eq!(state.receipts.len(), 1);
        assert!(state.receipts.contains_key("r2"));
    }

    #[test]
    fn state_with_receipts_round_trips() {
        let mut state = OriginState::new("o");
        insert(&mut state, "r", None, Some(1), "v");
        prune(&mut state, 5_000, &policy(), &idle(), None);
        let bytes = serde_json::to_vec(&state).unwrap();
        let back: OriginState = serde_json::from_slice(&bytes).unwrap();
        assert!(back.receipts["r"].outcome.is_some());
        let empty = serde_json::to_string(&OriginState::new("o")).unwrap();
        assert!(!empty.contains("receipts"));
    }

    #[test]
    fn a_create_under_an_evicted_run_is_refused() {
        let mut state = OriginState::new("o");
        insert(&mut state, "r", None, Some(1), "v");
        insert(&mut state, "r.1", Some("r"), Some(1), "c");
        insert(&mut state, "r.1.a", Some("r.1"), Some(1), "g");
        prune(&mut state, 5_000, &policy(), &idle(), None);
        let child = tags(&[(TAG_PARENT, "r"), (TAG_TARGET_KEY, TARGET)]);
        assert_eq!(evicted_owner(&state, "r.1", &child), Some("r"));
        let grandchild = tags(&[(TAG_PARENT, "r.1"), (TAG_TARGET_KEY, TARGET)]);
        assert_eq!(evicted_owner(&state, "r.1.a", &grandchild), Some("r"));
        let marker = tags(&[]);
        assert_eq!(evicted_owner(&state, "r/sleep", &marker), Some("r"));
        // A fresh root that merely shares a prefix is not refused.
        let fresh = tags(&[(TAG_TARGET_KEY, TARGET)]);
        assert_eq!(evicted_owner(&state, "r.2", &fresh), None);
        assert!(evicted_create(&state, "r.1", &child).unwrap().is_err());
        insert(&mut state, "r.2", None, None, "");
        let nested = tags(&[(TAG_PARENT, "r.2"), (TAG_TARGET_KEY, TARGET)]);
        assert_eq!(evicted_owner(&state, "r.2.1", &nested), None);
        assert_eq!(evicted_owner(&state, "r.2/marker", &marker), None);
    }

    #[test]
    fn overlapping_live_root_cannot_adopt_an_evicted_grandchild() {
        for live_before_eviction in [true, false] {
            let mut state = OriginState::new("o");
            insert(&mut state, "r", None, Some(3), "root");
            insert(&mut state, "r.a.1", Some("r"), Some(2), "child");
            insert(&mut state, "r.a.1/b", Some("r.a.1"), Some(1), "grandchild");
            if live_before_eviction {
                insert(&mut state, "r.a", None, None, "");
            }
            assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 1);
            if !live_before_eviction {
                insert(&mut state, "r.a", None, None, "");
            }
            let retry = tags(&[(TAG_PARENT, "r.a.1"), (TAG_TARGET, TARGET)]);
            assert!(matches!(
                evicted_create(&state, "r.a.1/b", &retry),
                Some(Err(_))
            ));
            let child = tags(&[(TAG_PARENT, "r.a"), (TAG_TARGET, TARGET)]);
            assert!(evicted_create(&state, "r.a.2", &child).is_none());
            assert!(evicted_create(&state, "r.a/marker", &tags(&[])).is_none());
        }
    }

    #[test]
    fn pressure_never_evicts_a_run_settled_by_the_current_request() {
        let mut state = OriginState::new("o");
        insert(&mut state, "old", None, Some(10), "v");
        insert(&mut state, "fresh", None, Some(4_999), "v");
        state.promises.get_mut("old").unwrap().param = value(&"p".repeat(600));
        let protect_after_seq = state.promises["old"].settlement_seq.unwrap();
        let protected = Protected::from_request(protect_after_seq, "null");
        assert_eq!(
            prune(&mut state, 5_000, &policy(), &protected, Some(squeeze(1))),
            1
        );
        assert!(state.receipts.contains_key("old"));
        assert!(state.promises.contains_key("fresh"));
    }

    #[test]
    fn pressure_evicts_oldest_first_and_stops_when_enough_is_freed() {
        let mut state = OriginState::new("o");
        for i in 0..5 {
            insert(
                &mut state,
                &format!("r{i}"),
                None,
                Some(4_000 + i),
                &"x".repeat(200),
            );
        }
        assert_eq!(
            prune(&mut state, 5_000, &policy(), &idle(), Some(squeeze(1))),
            1
        );
        assert!(state.receipts.contains_key("r0"));
        assert_eq!(state.promises.len(), 4);
    }

    #[test]
    fn pressure_trims_receipts_only_as_far_as_needed() {
        let mut state = OriginState::new("o");
        let big = RetentionPolicy {
            max_receipts: 100,
            ..policy()
        };
        for i in 0..4 {
            insert(&mut state, &format!("r{i}"), None, Some(10 + i), "v");
        }
        prune(&mut state, 5_000, &big, &idle(), None);
        assert_eq!(state.receipts.len(), 4);
        prune(&mut state, 5_000, &big, &idle(), Some(squeeze(1)));
        let mut kept: Vec<_> = state.receipts.keys().cloned().collect();
        kept.sort();
        assert_eq!(kept, ["r1", "r2", "r3"]);
    }

    #[test]
    fn a_family_member_without_a_target_keeps_the_family() {
        let mut state = OriginState::new("o");
        insert(&mut state, "r", None, Some(1), "v");
        insert(&mut state, "r.approval", Some("r"), Some(1), "a");
        state
            .promises
            .get_mut("r.approval")
            .unwrap()
            .tags
            .remove(TAG_TARGET_KEY);
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 0);
        assert_eq!(state.promises.len(), 2);
        insert(&mut state, "q", None, Some(1), "v");
        insert(&mut state, "q/marker", None, Some(1), "m");
        state
            .promises
            .get_mut("q/marker")
            .unwrap()
            .tags
            .remove(TAG_TARGET_KEY);
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 0);
    }

    #[test]
    fn journal_lookup_only_visits_possible_owner_lengths() {
        let id = "x/".repeat(65_536);
        let lengths = BTreeSet::from([1, 3, id.len() - 1, id.len(), id.len() + 2]);
        assert_eq!(
            journal_prefixes(&id, &lengths)
                .map(str::len)
                .collect::<Vec<_>>(),
            [id.len() - 1, 3, 1]
        );
    }

    #[test]
    fn legacy_targeted_timers_and_global_promises_stay_under_pressure() {
        let mut state = OriginState::new("o");
        for (tag, value) in [
            (crate::constants::TAG_TIMER, "true"),
            (TAG_EXTERNAL, "true"),
            (TAG_SCOPE, "global"),
        ] {
            insert(&mut state, tag, None, Some(1), "v");
            state
                .promises
                .get_mut(tag)
                .unwrap()
                .tags
                .insert(tag.into(), value.into());
        }
        assert_eq!(
            prune(&mut state, 5_000, &policy(), &idle(), Some(squeeze(1))),
            0
        );
        assert_eq!(state.promises.len(), 3);
    }

    #[test]
    fn pressure_keeps_named_callbacks_and_resumes_consumed_by_acquire() {
        let mut state = OriginState::new("o");
        insert(&mut state, "waiter", None, None, "");
        insert(&mut state, "resumed", None, Some(1), "v");
        insert(&mut state, "root", None, Some(1), "v");
        insert(&mut state, "root.1", Some("root"), Some(1), "v");
        state
            .tasks
            .get_mut("waiter")
            .unwrap()
            .resumes
            .push("resumed".to_owned());
        let protected = Protected::capture(&state, r#"{"id":"waiter"}"#);
        state.tasks.get_mut("waiter").unwrap().resumes.clear();
        assert_eq!(
            prune(&mut state, 5_000, &policy(), &protected, Some(squeeze(1))),
            1
        );
        assert!(state.promises.contains_key("resumed"));

        let callback = Protected::capture(
            &state,
            r#"{"actions":[{"data":{"awaited":"resumed","awaiter":"waiter"}}]}"#,
        );
        assert_eq!(
            prune(&mut state, 5_000, &policy(), &callback, Some(squeeze(1))),
            0
        );
        assert!(state.promises.contains_key("resumed"));
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 1);
    }

    #[test]
    fn an_archive_reference_survives_ordinary_and_pressured_eviction() {
        let mut state = OriginState::new("o");
        insert(&mut state, "root", None, Some(1), "v");
        state.promises.get_mut("root").unwrap().tags.insert(
            crate::constants::TAG_ARCHIVE.to_owned(),
            "reference".to_owned(),
        );
        for pressure in [None, Some(squeeze(1))] {
            assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), pressure), 0);
            assert!(state.promises.contains_key("root"));
            assert!(state.receipts.is_empty());
        }
        state
            .promises
            .get_mut("root")
            .unwrap()
            .tags
            .remove(crate::constants::TAG_ARCHIVE);
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 1);
    }

    #[test]
    fn a_waiting_task_or_open_signal_inbox_keeps_the_run() {
        let mut state = OriginState::new("o");
        insert(&mut state, "awaited", None, Some(1), "v");
        insert(&mut state, "waiter", None, None, "");
        state.tasks.get_mut("waiter").unwrap().resumes = vec!["awaited".to_owned()];
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 0);
        assert!(state.promises.contains_key("awaited"));

        let mut state = OriginState::new("o");
        insert(&mut state, "gen", None, Some(1), "v");
        let mut inbox = crate::store::SignalInbox::new("inbox");
        inbox.generation_task = Some("gen".to_owned());
        state.inboxes.insert("inbox".to_owned(), inbox);
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 0);
        state.inboxes.get_mut("inbox").unwrap().state = "terminal".to_owned();
        assert_eq!(prune(&mut state, 5_000, &policy(), &idle(), None), 1);
    }

    #[test]
    fn an_unconfigured_process_does_not_evict() {
        assert_eq!(super::policy().window_ms, 0);
    }
}
