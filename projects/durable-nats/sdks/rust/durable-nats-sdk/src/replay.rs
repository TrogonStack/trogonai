//! Replay debugger: re-run a stored execution against the code currently
//! registered, without writing anything.
//!
//! The registered function runs in a read-only mode of [`Context`]. Every call
//! is checked against the stored journal; the first call that would write (a
//! new child, a pending child to wait on) or that does not match the stored
//! child stops the replay and becomes the report's outcome.

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::Stream;
use serde_json::Value as JsonValue;

use crate::context::{CallKind, Context, DependencyMap};
use crate::durable::{
    unconsumed_child, ChildIdSequencer, ChildIdentity, DurableEngine, EffectsCache,
};
use crate::error::{ClientError, Result};
use crate::network::{Network, NetworkConnectionState, Transport};
use crate::promises::PromiseClient;
#[cfg(feature = "payload-protection")]
use crate::protection::{Field, Outcome};
use crate::wire::Value;
use crate::worker::Registry;

/// What the journal holds for a child at the moment a call reached it.
#[derive(Debug, Clone)]
pub enum StoredOutcome {
    Resolved(Value),
    Rejected(Value),
    Pending,
    Absent,
}

/// One call the replayed code made, in order.
#[derive(Debug, Clone)]
pub struct ReplayCall {
    pub seq: u32,
    pub child_id: String,
    pub kind: CallKind,
    pub function: Option<String>,
    pub stored: StoredOutcome,
}

/// How a replay ended.
#[derive(Debug, Clone)]
pub enum ReplayOutcome {
    /// The function returned. `matches_stored` is `None` while the root is pending.
    Completed {
        value: Value,
        matches_stored: Option<bool>,
    },
    /// The function returned an error. `matches_stored` is `None` while the root is pending.
    Failed {
        error: String,
        matches_stored: Option<bool>,
    },
    /// A call did not match the stored child, or the function returned with
    /// stored children left unconsumed. `expected` and `found` tell which:
    /// `ChildIdentity::Arguments` is an argument mismatch and
    /// `ChildIdentity::Returned` as `found` is an unconsumed journal.
    Diverged {
        child_id: String,
        expected: ChildIdentity,
        found: ChildIdentity,
    },
    /// The code made a call past the end of the journal, or into a gap.
    NewEffect { child_id: String },
    /// The code reached a child that is still pending.
    Frontier { child_id: String },
}

/// The result of a replay.
#[derive(Debug, Clone)]
pub struct ReplayReport {
    pub root_id: String,
    pub function: String,
    pub calls: Vec<ReplayCall>,
    pub outcome: ReplayOutcome,
    /// Network calls attempted by the replay, including rejected writes.
    pub provider_calls: usize,
}

/// Read-only network boundary for replay.
///
/// Only the journal reads `promise.get` and `promise.search` pass through.
/// Every other request is rejected before it reaches the wrapped transport.
pub struct ReadOnlyNetwork {
    inner: Arc<dyn Network>,
}

impl ReadOnlyNetwork {
    pub fn new(inner: Arc<dyn Network>) -> Self {
        Self { inner }
    }
}

#[async_trait::async_trait]
impl Network for ReadOnlyNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let kind = serde_json::from_str::<JsonValue>(&request_json)
            .ok()
            .and_then(|request| request["kind"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if kind != "promise.get" && kind != "promise.search" {
            return Err(ClientError::ReplayReadOnly { operation: kind });
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        Err(ClientError::ReplayReadOnly {
            operation: "subscribe".to_owned(),
        })
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        self.inner.connection_state()
    }
}

struct CountingNetwork {
    inner: Arc<dyn Network>,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Network for CountingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        self.inner.connection_state()
    }
}

#[derive(Default)]
pub(crate) struct ReplaySink {
    calls: Mutex<Vec<ReplayCall>>,
    stop: Mutex<Option<ReplayOutcome>>,
}

impl ReplaySink {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.lock().expect("replay sink poisoned").is_some()
    }

    pub(crate) fn record(&self, call: ReplayCall) {
        self.calls.lock().expect("replay sink poisoned").push(call);
    }

    pub(crate) fn stop(&self, outcome: ReplayOutcome) -> ClientError {
        let mut slot = self.stop.lock().expect("replay sink poisoned");
        if slot.is_none() {
            *slot = Some(outcome);
        }
        ClientError::ReplayStopped
    }

    fn take_stop(&self) -> Option<ReplayOutcome> {
        self.stop.lock().expect("replay sink poisoned").take()
    }

    fn take_calls(&self) -> Vec<ReplayCall> {
        std::mem::take(&mut *self.calls.lock().expect("replay sink poisoned"))
    }
}

/// Replay the execution rooted at `root_id` with the code in `registry`.
///
/// Performs only reads; never creates or settles a promise and never contacts
/// a worker.
pub async fn replay(
    transport: Arc<Transport>,
    registry: &Registry,
    root_id: &str,
) -> Result<ReplayReport> {
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let replay_network: Arc<dyn Network> = Arc::new(CountingNetwork {
        inner: Arc::new(ReadOnlyNetwork::new(transport.network())),
        calls: provider_calls.clone(),
    });
    #[cfg(feature = "payload-protection")]
    let transport = Arc::new(Transport::with_codec(
        replay_network,
        transport.origin(),
        transport.codec().as_ref().clone(),
    ));
    #[cfg(not(feature = "payload-protection"))]
    let transport = Arc::new(Transport::new(replay_network, transport.origin()));

    let root = PromiseClient::new(transport.clone()).get(root_id).await?;
    let function = root
        .tags
        .get("workflow:fn")
        .or_else(|| root.tags.get("workflow:target"))
        .cloned()
        .unwrap_or_else(|| root.id.clone());
    let f = registry
        .get(&function)
        .ok_or_else(|| ClientError::NotFound {
            id: function.clone(),
        })?;

    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(transport.clone())
        .load_cache(root_id, &cache)
        .await?;

    let sink = Arc::new(ReplaySink::default());
    let sequencer = Arc::new(ChildIdSequencer::new());
    let ctx = Context::for_replay(
        root_id,
        cache.clone(),
        sequencer.clone(),
        transport.clone(),
        Arc::new(DependencyMap::new()),
        sink.clone(),
    );

    #[cfg(feature = "payload-protection")]
    let root_param =
        transport
            .codec()
            .decode_to_clear(&root.param, root_id, Field::Param, None, None)?;
    #[cfg(not(feature = "payload-protection"))]
    let root_param = root.param.clone();

    let result = f(ctx, vec![root_param]).await;

    let unconsumed = match unconsumed_child(root_id, &cache, &sequencer).await {
        Some(ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        }) => Some(ReplayOutcome::Diverged {
            child_id,
            expected,
            found,
        }),
        _ => None,
    };

    let outcome = match sink.take_stop().or(unconsumed) {
        Some(stop) => stop,
        None => match result {
            Ok(value) => {
                #[cfg(feature = "payload-protection")]
                let matches_stored = root.is_settled().then(|| {
                    root.is_resolved()
                        && protected_value_matches(&transport, &root, &value).unwrap_or(false)
                });
                #[cfg(not(feature = "payload-protection"))]
                let matches_stored = root
                    .is_settled()
                    .then(|| root.is_resolved() && root.value.data == value.data);
                ReplayOutcome::Completed {
                    value,
                    matches_stored,
                }
            }
            Err(e) => {
                let error = e.to_string();
                #[cfg(feature = "payload-protection")]
                let matches_stored = root.is_settled().then(|| {
                    root.is_rejected()
                        && transport
                            .codec()
                            .decode_rejection_message(&root.value, root_id)
                            .is_ok_and(|message| message == error)
                });
                #[cfg(not(feature = "payload-protection"))]
                let matches_stored = root.is_settled().then(|| {
                    root.is_rejected() && root.value.data.as_deref() == Some(error.as_str())
                });
                ReplayOutcome::Failed {
                    error,
                    matches_stored,
                }
            }
        },
    };

    Ok(ReplayReport {
        root_id: root_id.to_owned(),
        function,
        calls: sink.take_calls(),
        outcome,
        provider_calls: provider_calls.load(Ordering::SeqCst),
    })
}

#[cfg(feature = "payload-protection")]
fn protected_value_matches(
    transport: &Transport,
    root: &crate::wire::DurablePromise,
    value: &Value,
) -> Result<bool> {
    if !transport.codec().is_protected() {
        return Ok(root.value.data == value.data);
    }
    let stored = transport.codec().decode_to_clear(
        &root.value,
        &root.id,
        Field::Value,
        Some(Outcome::Resolved),
        None,
    )?;
    let stored = crate::codec::decode::<JsonValue>(&stored)?;
    let produced = crate::codec::decode::<JsonValue>(value)?;
    Ok(stored == produced)
}

// ─── Pending runs ─────────────────────────────────────────────────────────────

/// Page size and run limit for [`replay_pending`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PendingOptions {
    /// Promises requested per `promise.search` page; the server default when `None`.
    pub page_size: Option<u32>,
    /// Stop after this many root runs have been replayed.
    pub limit: Option<usize>,
}

/// How many replayed runs ended in each outcome.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutcomeCounts {
    pub completed: usize,
    pub failed: usize,
    pub diverged: usize,
    pub new_effect: usize,
    pub frontier: usize,
}

impl OutcomeCounts {
    fn record(&mut self, outcome: &ReplayOutcome) {
        match outcome {
            ReplayOutcome::Completed { .. } => self.completed += 1,
            ReplayOutcome::Failed { .. } => self.failed += 1,
            ReplayOutcome::Diverged { .. } => self.diverged += 1,
            ReplayOutcome::NewEffect { .. } => self.new_effect += 1,
            ReplayOutcome::Frontier { .. } => self.frontier += 1,
        }
    }
}

/// The result of replaying every pending root run of one function.
#[derive(Debug, Clone)]
pub struct PendingReport {
    pub function: String,
    pub runs: Vec<ReplayReport>,
    pub counts: OutcomeCounts,
    /// True when the caller's limit stopped the inventory scan.
    pub truncated: bool,
    /// True when pagination returned an internally inconsistent inventory.
    pub inventory_uncertain: bool,
}

impl PendingReport {
    /// True only when the complete inventory was scanned without divergence
    /// or a new effect.
    pub fn safe_to_deploy(&self) -> bool {
        !self.truncated
            && !self.inventory_uncertain
            && self.counts.diverged == 0
            && self.counts.new_effect == 0
    }
}

/// Whether a promise is the root of a run of the function, as opposed to a
/// child, version marker, in-flight marker, or recorded
/// `now`/`random`/`uuid`.
///
/// Roots are created by the client with `workflow:fn` and without
/// `workflow:branch`. Every journal entry the SDK writes carries
/// `workflow:branch`, and markers carry `workflow:version` or `workflow:marker`.
fn is_root_run(promise: &crate::wire::DurablePromise, function: &str) -> bool {
    let tags = &promise.tags;
    tags.get("workflow:fn").map(String::as_str) == Some(function)
        && !tags.contains_key("workflow:branch")
        && !tags.contains_key("workflow:version")
        && !tags.contains_key("workflow:marker")
        && !tags.contains_key("workflow:timer")
}

/// Replay every pending root run of `function` against the code in `registry`.
///
/// Lists the runs with `promise.search` (state pending, tag `workflow:fn`),
/// following cursors, and replays each with [`replay`]. Performs only
/// `promise.get` and `promise.search`; never writes.
pub async fn replay_pending(
    transport: Arc<Transport>,
    registry: &Registry,
    function: &str,
    options: PendingOptions,
) -> Result<PendingReport> {
    use crate::promises::SearchOptions;

    let promises = PromiseClient::new(transport.clone());
    let mut runs = Vec::new();
    let mut counts = OutcomeCounts::default();
    let mut cursor = None;
    let mut truncated = false;
    let mut inventory_uncertain = false;
    let mut seen_root_ids = HashSet::new();
    let mut last_root_id: Option<String> = None;
    let mut inventory_token: Option<String> = None;
    let mut inventory_revision: Option<u64> = None;
    let mut inventory_count: Option<usize> = None;

    'pages: loop {
        let page = promises
            .search(SearchOptions {
                state: Some("pending".to_owned()),
                tags: [("workflow:fn".to_owned(), function.to_owned())].into(),
                limit: options.page_size,
                cursor: cursor.take(),
                inventory_token: inventory_token.clone(),
            })
            .await?;
        match (
            page.inventory_token.as_ref(),
            page.inventory_revision,
            page.inventory_count,
            page.inventory_complete,
        ) {
            (Some(token), Some(revision), Some(count), Some(complete)) => {
                if inventory_token
                    .as_deref()
                    .is_some_and(|previous| previous != token)
                    || inventory_revision.is_some_and(|previous| previous != revision)
                    || inventory_count.is_some_and(|previous| previous != count)
                    || complete != page.cursor.is_none()
                {
                    inventory_uncertain = true;
                }
                inventory_token = Some(token.clone());
                inventory_revision = Some(revision);
                inventory_count = Some(count);
            }
            _ => inventory_uncertain = true,
        }
        if options
            .page_size
            .is_some_and(|size| page.promises.len() >= size as usize && page.cursor.is_none())
        {
            inventory_uncertain = true;
        }
        for promise in page.promises.iter().filter(|p| is_root_run(p, function)) {
            if !seen_root_ids.insert(promise.id.clone())
                || last_root_id
                    .as_deref()
                    .is_some_and(|last| promise.id.as_str() <= last)
            {
                inventory_uncertain = true;
            }
            last_root_id = Some(promise.id.clone());
            if options.limit.is_some_and(|limit| runs.len() >= limit) {
                truncated = true;
                break 'pages;
            }
            let report = replay(transport.clone(), registry, &promise.id).await?;
            counts.record(&report.outcome);
            runs.push(report);
        }
        match page.cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }

    Ok(PendingReport {
        function: function.to_owned(),
        runs,
        counts,
        truncated,
        inventory_uncertain,
    })
}
