//! Durable execution engine: child-promise cache, child-ID sequencing, and
//! the suspend/resume protocol.
//!
//! # How replay works
//!
//! Every child invocation (`ctx.run`, `ctx.sleep`, …) gets a deterministic ID:
//! `<parent_task_id>/<seq>` where `seq` is a per-execution monotonic counter
//! that starts at 0. The counter is incremented each time a child is opened,
//! not when it settles, so the IDs are the same on every execution of the same
//! parent function.
//!
//! On first run the child promise does not exist; the engine creates it and
//! either:
//! - executes the child inline (local `Run`), or
//! - suspends the parent task via `task.suspend` and waits for the server to
//!   re-deliver an `execute` message once the child settles.
//!
//! On resume the worker calls `DurableEngine::load_cache` which issues
//! bounded `promise.get` reads for consecutive child IDs until it hits
//! a 404. Settled and pending children are placed in `EffectsCache`; when the
//! function runs again each call compares its identity with the stored child,
//! returns the stored outcome of settled children, and continues from the
//! first pending one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use durable_nats_tracing::operation;
use tokio::sync::Mutex;

use crate::error::{malformed_reply, ClientError, Result};
use crate::network::Transport;
use crate::wire::{DurablePromise, Value};

// ─── ChildIdentity ────────────────────────────────────────────────────────────

/// Header key on a rejected value that marks the rejection as an interruption.
pub const ERROR_HEADER: &str = "workflow:error";

/// Header value paired with [`ERROR_HEADER`] for interrupted effects.
pub const INTERRUPTED: &str = "interrupted";

/// Which call created a child promise, derived from the tags it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildIdentity {
    /// `step`, `rpc`, or `detached`: the function name, from `workflow:fn`
    /// when present, otherwise `workflow:target`.
    Function(String),
    /// `sleep`: `workflow:timer` is `true`.
    Timer,
    /// The promise carries neither tag. Never checked against a call.
    Unrecognized,
    /// Not an identity: the digest of a call's encoded arguments, reported by
    /// an argument mismatch.
    Arguments(ArgsDigest),
    /// Not an identity: the durable function returned while stored children
    /// were still unconsumed.
    Returned,
}

impl ChildIdentity {
    /// The identity recorded on a stored child promise.
    pub fn of(promise: &DurablePromise) -> Self {
        if promise.tags.get("workflow:timer").map(String::as_str) == Some("true") {
            return Self::Timer;
        }
        match promise
            .tags
            .get("workflow:fn")
            .or_else(|| promise.tags.get("workflow:target"))
        {
            Some(name) => Self::Function(name.clone()),
            None => Self::Unrecognized,
        }
    }

    /// Compare the identity stored on `stored` with the identity of the
    /// current call, before the child is used in any way.
    pub fn verify(stored: &DurablePromise, found: &ChildIdentity) -> Result<()> {
        let expected = Self::of(stored);
        if expected == Self::Unrecognized || &expected == found {
            Ok(())
        } else {
            Err(ClientError::Nondeterminism {
                child_id: stored.id.clone(),
                expected,
                found: found.clone(),
            })
        }
    }
}

impl std::fmt::Display for ChildIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Function(name) => write!(f, "function \"{name}\""),
            Self::Timer => write!(f, "timer"),
            Self::Unrecognized => write!(f, "unrecognized"),
            Self::Arguments(digest) => write!(f, "arguments {digest}"),
            Self::Returned => write!(f, "returned"),
        }
    }
}

/// Tag that records the digest of the arguments a child was created with.
pub const ARGS_TAG: &str = "workflow:args";

/// Tag that records the root run a child belongs to.
///
/// This is additive: child IDs and the pre-existing journal tags are
/// unchanged. It lets a child task resolve the actual root run even when the
/// run ID itself contains `/` or the child is nested.
pub const RUN_TAG: &str = "workflow:run";

/// Lowercase hex SHA-256 of the canonical JSON of a call's arguments.
///
/// Object keys are serialized in sorted order, so equal arguments always give
/// the same digest. The digest is taken before the codec's base64 and
/// encryption steps, which keeps it independent of the encryptor.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArgsDigest(String);

impl ArgsDigest {
    #[cfg(feature = "payload-protection")]
    pub(crate) fn from_string(value: String) -> Self {
        Self(value)
    }

    pub fn of(args: &[Value]) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let canonical = serde_json::to_vec(&serde_json::to_value(args)?)?;
        Ok(Self(format!("{:x}", Sha256::digest(canonical))))
    }

    /// The digest recorded on a stored child, when it carries one.
    pub fn stored(promise: &DurablePromise) -> Option<Self> {
        promise.tags.get(ARGS_TAG).map(|d| Self(d.clone()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Compare the digest stored on `stored` with the digest of the current
    /// call. A stored child without the tag is not checked.
    pub fn verify(stored: &DurablePromise, found: &ArgsDigest) -> Result<()> {
        match Self::stored(stored) {
            Some(expected) if &expected != found => Err(ClientError::Nondeterminism {
                child_id: stored.id.clone(),
                expected: ChildIdentity::Arguments(expected),
                found: ChildIdentity::Arguments(found.clone()),
            }),
            _ => Ok(()),
        }
    }
}

impl std::fmt::Display for ArgsDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether the error is the task suspending, which is not a return of the
/// durable function.
pub fn is_suspension(error: &ClientError) -> bool {
    matches!(error, ClientError::NetworkError(e) if e.to_string().contains("task suspended"))
}

/// Whether the attempt ended after a call failed on the server or the network
/// and so must be released for retry, whatever the function returned.
///
/// The function may have caught the failure and returned a value or another
/// error, which would otherwise be settled. A suspension is not released.
pub fn attempt_aborted<T>(result: &Result<T>, sequencer: &ChildIdSequencer) -> bool {
    sequencer.aborted() && !matches!(result, Err(e) if is_suspension(e))
}

/// Fail a finished live attempt that left stored children unconsumed.
///
/// `result` passes through unchanged when the function suspended, diverged,
/// hit a transient error, ended because a call failed on the server or the
/// network, or consumed the whole journal. Otherwise the code
/// took a different path than the stored run and the result becomes a
/// nondeterminism error naming the first unconsumed child.
pub async fn ensure_journal_consumed<T>(
    result: Result<T>,
    parent_id: &str,
    cache: &EffectsCache,
    sequencer: &ChildIdSequencer,
) -> Result<T> {
    if sequencer.ambiguous() {
        return result;
    }
    if result.is_err() && sequencer.aborted() {
        return result;
    }
    match &result {
        Err(
            ClientError::Nondeterminism { .. }
            | ClientError::LeaseLost(_)
            | ClientError::Transient(_)
            | ClientError::ReplayStopped,
        ) => return result,
        Err(e) if is_suspension(e) => return result,
        _ => {}
    }
    match unconsumed_child(parent_id, cache, sequencer).await {
        Some(error) => Err(error),
        None => result,
    }
}

/// The nondeterminism error for the first stored child past the last position
/// claimed, if there is one.
pub async fn unconsumed_child(
    parent_id: &str,
    cache: &EffectsCache,
    sequencer: &ChildIdSequencer,
) -> Option<ClientError> {
    let position = sequencer.position().await;
    if position >= cache.journal_len().await {
        return None;
    }
    let child_id = format!("{parent_id}/{position}");
    let expected = cache
        .get(&child_id)
        .await
        .map(|p| ChildIdentity::of(&p))
        .unwrap_or(ChildIdentity::Unrecognized);
    Some(ClientError::Nondeterminism {
        child_id,
        expected,
        found: ChildIdentity::Returned,
    })
}

/// The rejection value that reports an interrupted effect.
pub fn interrupted_value() -> Value {
    Value {
        headers: Some(HashMap::from([(
            ERROR_HEADER.to_owned(),
            INTERRUPTED.to_owned(),
        )])),
        data: Some(INTERRUPTED.to_owned()),
    }
}

/// Whether a value carries the interrupted marker.
pub fn is_interrupted(value: &Value) -> bool {
    value
        .headers
        .as_ref()
        .and_then(|h| h.get(ERROR_HEADER))
        .map(String::as_str)
        == Some(INTERRUPTED)
}

/// The caller-visible outcome of a settled child promise.
pub fn outcome_of(promise: &DurablePromise) -> Result<Value> {
    if promise.is_resolved() {
        Ok(promise.value.clone())
    } else if is_interrupted(&promise.value) {
        Err(ClientError::Interrupted {
            child_id: promise.id.clone(),
        })
    } else {
        Err(ClientError::Rejected(
            promise
                .value
                .data
                .clone()
                .unwrap_or_else(|| "rejected".to_owned()),
        ))
    }
}

// ─── ParamHeaders ─────────────────────────────────────────────────────────────

/// Headers a caller attaches to the `param` of a child it creates.
///
/// The server stores them without interpreting them, and they never reach the
/// callee as arguments. They are not part of the [`ArgsDigest`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamHeaders(HashMap<String, String>);

impl ParamHeaders {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.0.insert(key.into(), value.into());
        self
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The headers stored on a child's param.
    pub fn of(promise: &DurablePromise) -> Self {
        Self(promise.param.headers.clone().unwrap_or_default())
    }

    /// `param` with these headers merged over the ones it already has.
    pub fn apply(&self, mut param: Value) -> Value {
        if !self.0.is_empty() {
            param
                .headers
                .get_or_insert_with(HashMap::new)
                .extend(self.0.clone());
        }
        param
    }

    /// Check that a child returned by `promise.create` holds these headers.
    ///
    /// A create is idempotent by ID, so a different holder means another
    /// attempt created the child first with other headers. This attempt must
    /// not continue with values the journal does not hold.
    pub fn verify(&self, created: &DurablePromise) -> Result<()> {
        let stored = created.param.headers.as_ref();
        for (key, value) in &self.0 {
            if stored.and_then(|h| h.get(key)) != Some(value) {
                return Err(ClientError::Transient(format!(
                    "child {} was created with different header {key}",
                    created.id
                )));
            }
        }
        Ok(())
    }
}

// ─── EffectsCache ─────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
struct CacheState {
    promises: HashMap<String, DurablePromise>,
    journal_len: u32,
}

/// Shared cache of child promises loaded from the journal.
///
/// Keyed by child promise ID (`<parent>/<seq>`). Both settled and pending
/// children are kept so a call can compare identities and detect children a
/// previous attempt left open. Values are stored raw so that deserialisation
/// can happen at the call-site with the correct type.
#[derive(Debug, Default)]
pub struct EffectsCache {
    requires_restore: AtomicBool,
    inner: Mutex<CacheState>,
}

impl EffectsCache {
    pub(crate) fn requires_restore(&self) -> bool {
        self.requires_restore.load(Ordering::Acquire)
    }

    pub(crate) fn restored(&self) {
        self.requires_restore.store(false, Ordering::Release);
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a promise into the cache.
    pub async fn insert(&self, promise: DurablePromise) {
        self.inner
            .lock()
            .await
            .promises
            .insert(promise.id.clone(), promise);
    }

    /// Look up a promise by ID in any state; returns `None` if not cached.
    pub async fn get(&self, id: &str) -> Option<DurablePromise> {
        self.inner.lock().await.promises.get(id).cloned()
    }

    /// Look up a promise by ID; returns `None` if not cached or still pending.
    pub async fn get_settled(&self, id: &str) -> Option<DurablePromise> {
        let map = self.inner.lock().await;
        let p = map.promises.get(id)?;
        if p.is_settled() {
            Some(p.clone())
        } else {
            None
        }
    }

    /// The number of children found when the journal was loaded.
    pub async fn journal_len(&self) -> u32 {
        self.inner.lock().await.journal_len
    }

    async fn set_journal_len(&self, len: u32) {
        self.inner.lock().await.journal_len = len;
    }

    /// Only completed markers can authorize skipping a prefix. A create
    /// interrupted before settlement must be reached again by replay.
    pub(crate) async fn latest_checkpoint(&self, parent: &str) -> Option<(u32, DurablePromise)> {
        let inner = self.inner.lock().await;
        inner
            .promises
            .values()
            .filter_map(|promise| {
                if !promise.is_resolved()
                    || promise.tags.get("workflow:fn")?.as_str()
                        != crate::context::CHECKPOINT_FUNCTION
                {
                    return None;
                }
                let seq = journal_sequence(parent, &promise.id)?;
                (seq < inner.journal_len).then_some((seq, promise))
            })
            .max_by_key(|(seq, _)| *seq)
            .map(|(seq, promise)| (seq, promise.clone()))
    }
}

// A numeric suffix alone is insufficient: IDs with leading zeroes or an
// explicit plus sign are not the children issued by the sequencer.
pub(crate) fn journal_sequence(parent: &str, id: &str) -> Option<u32> {
    let suffix = id.strip_prefix(parent)?.strip_prefix('/')?;
    let seq = suffix.parse::<u32>().ok()?;
    (seq < u32::MAX && seq.to_string() == suffix).then_some(seq)
}

// ─── ChildIdSequencer ─────────────────────────────────────────────────────────

/// Monotonically incrementing counter, one per function execution, shared via
/// `Arc` across every `ctx.run/sleep/rpc/detached` call so that ID assignment
/// happens in source-code order (not async-task scheduling order).
#[derive(Debug, Default)]
pub struct ChildIdSequencer {
    next: Mutex<u32>,
    aborted: AtomicBool,
    ambiguous: AtomicBool,
    ownership_lost: AtomicBool,
}

impl ChildIdSequencer {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn next_id(&self, parent_id: &str) -> String {
        self.claim(parent_id).await.1
    }

    /// Claim the next sequence number and return it with the child ID.
    pub async fn claim(&self, parent_id: &str) -> (u32, String) {
        let mut guard = self.next.lock().await;
        let seq = *guard;
        *guard += 1;
        (seq, format!("{}/{}", parent_id, seq))
    }

    /// Record that a call failed on the server or the network, so the function
    /// ended because of that failure and not because its code took a shorter
    /// path.
    pub fn mark_aborted(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    /// Whether a call failed on the server or the network.
    pub fn aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    /// Record that an unrecognized reply makes the attempt's outcome
    /// ambiguous. The worker must stop without settling or releasing.
    pub fn mark_ambiguous(&self) {
        self.ambiguous.store(true, Ordering::SeqCst);
    }

    /// Whether an unrecognized reply was observed during this attempt.
    pub fn ambiguous(&self) -> bool {
        self.ambiguous.load(Ordering::SeqCst)
    }

    /// Record that a heartbeat or task-scoped reply proved the lease moved.
    pub fn mark_ownership_lost(&self) {
        self.ownership_lost.store(true, Ordering::SeqCst);
    }

    /// Whether the worker must stop acting as the task owner.
    pub fn ownership_lost(&self) -> bool {
        self.ownership_lost.load(Ordering::SeqCst)
    }

    /// The number of sequence numbers claimed so far.
    pub async fn position(&self) -> u32 {
        *self.next.lock().await
    }

    pub(crate) async fn restore_position(&self, position: u32) -> Result<()> {
        let mut next = self.next.lock().await;
        if *next != 0 {
            return Err(ClientError::Terminal(
                "restore must precede journal calls".into(),
            ));
        }
        *next = position;
        Ok(())
    }
}

// ─── DurableEngine ────────────────────────────────────────────────────────────

/// Pre-loads child promise state from the server into a cache so that a
/// resumed function can skip already-settled steps without network round-trips.
///
/// Each page starts at the first unread child. Only a 404 ends the journal:
/// byte limits and older servers can return short pages before the end.
pub struct DurableEngine {
    transport: Arc<Transport>,
}

impl DurableEngine {
    pub fn new(transport: Arc<Transport>) -> Self {
        Self { transport }
    }

    /// Load a fresh cache for an application that restores state before any
    /// journaled operation. Search pages sort IDs lexically, so compare the
    /// numeric sequence across all pages. Pending writes belong to the tail.
    pub async fn load_checkpoint_cache(
        &self,
        parent_id: &str,
        cache: &EffectsCache,
    ) -> Result<u32> {
        use crate::context::CHECKPOINT_FUNCTION;
        use crate::promises::{PromiseClient, SearchOptions};

        let client = PromiseClient::new(self.transport.clone());
        let mut query = SearchOptions {
            state: Some("resolved".into()),
            tags: [
                ("workflow:parent".into(), parent_id.to_owned()),
                ("workflow:fn".into(), CHECKPOINT_FUNCTION.into()),
            ]
            .into(),
            ..Default::default()
        };
        let mut latest = None;
        loop {
            let page = operation("search checkpoints", client.search(query.clone())).await?;
            for marker in page.promises {
                if let Some(seq) = journal_sequence(parent_id, &marker.id) {
                    latest = Some(seq.max(latest.unwrap_or(0)));
                }
            }
            let Some(cursor) = page.cursor else { break };
            if query.cursor.as_ref() == Some(&cursor) {
                return Err(ClientError::Transient(
                    "checkpoint search did not advance".into(),
                ));
            }
            query.cursor = Some(cursor);
        }
        let Some(seq) = latest else {
            return self.load_cache(parent_id, cache).await;
        };
        // Fetch through the normal validated read path before omitting a prefix.
        let marker =
            operation("read checkpoint", client.get(&format!("{parent_id}/{seq}"))).await?;
        if journal_sequence(parent_id, &marker.id) != Some(seq)
            || !marker.is_resolved()
            || !query
                .tags
                .iter()
                .all(|(k, v)| marker.tags.get(k) == Some(v))
        {
            return Err(ClientError::Transient(
                "checkpoint changed during load".into(),
            ));
        }
        cache.insert(marker).await;
        cache.requires_restore.store(true, Ordering::Release);
        self.load_cache_from(parent_id, cache, seq + 1).await
    }

    /// Load the journal of `parent_id` into `cache`, settled and pending
    /// children alike, and record its length.
    /// Stops on the first 404 and returns the number of children found.
    pub async fn load_cache(&self, parent_id: &str, cache: &EffectsCache) -> Result<u32> {
        self.load_cache_from(parent_id, cache, 0).await
    }

    pub(crate) async fn load_cache_from(
        &self,
        parent_id: &str,
        cache: &EffectsCache,
        mut seq: u32,
    ) -> Result<u32> {
        let promises = crate::promises::PromiseClient::new(self.transport.clone());
        let mut batch = true;
        loop {
            let child_id = format!("{parent_id}/{seq}");
            let page = operation("read journal batch", async {
                let result = promises.journal_page(&child_id, batch).await;
                // Older Connect servers may reject the unknown request field.
                let result = match result {
                    Err(ClientError::ServerError { code: 400, .. }) if batch => {
                        batch = false;
                        promises.journal_page(&child_id, false).await
                    }
                    other => other,
                };
                match result {
                    Ok(page) => Ok(Some(page)),
                    Err(ClientError::ServerError { code: 404, .. }) => Ok(None),
                    Err(e) if e.is_ambiguous_reply() => Err(e),
                    Err(e) => Err(ClientError::Transient(format!(
                        "journal load failed at {child_id}: {e}"
                    ))),
                }
            })
            .await?;
            let Some(page) = page else { break };
            for promise in &page {
                if journal_sequence(parent_id, &promise.id) != Some(seq) {
                    return Err(malformed_reply("nonconsecutive journal response"));
                }
                seq += 1;
            }
            for promise in page {
                cache.insert(promise).await;
            }
        }
        cache.set_journal_len(seq).await;
        Ok(seq)
    }

    /// Create a child promise for a `Run` step and create a task for it.
    ///
    /// Returns the created `DurablePromise`. If the promise already exists (idempotent
    /// re-run), returns the existing one from the server.
    pub async fn create_child_promise(
        &self,
        child_id: &str,
        parent_id: &str,
        fn_name: &str,
        param: Value,
        args: &ArgsDigest,
        target: Option<&str>,
    ) -> Result<DurablePromise> {
        self.create_child_promise_inner(
            None,
            child_id,
            parent_id,
            fn_name,
            None,
            param,
            args,
            target,
            false,
            i64::MAX,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_child_promise_for_run_with_version(
        &self,
        run_id: &str,
        child_id: &str,
        parent_id: &str,
        fn_name: &str,
        version: Option<&str>,
        param: Value,
        args: &ArgsDigest,
        target: Option<&str>,
    ) -> Result<DurablePromise> {
        self.create_child_promise_inner(
            Some(run_id),
            child_id,
            parent_id,
            fn_name,
            version,
            param,
            args,
            target,
            false,
            i64::MAX,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_child_promise_with_timeout_for_run_with_version(
        &self,
        run_id: &str,
        child_id: &str,
        parent_id: &str,
        fn_name: &str,
        version: Option<&str>,
        param: Value,
        args: &ArgsDigest,
        target: Option<&str>,
        timeout_at: i64,
    ) -> Result<DurablePromise> {
        self.create_child_promise_inner(
            Some(run_id),
            child_id,
            parent_id,
            fn_name,
            version,
            param,
            args,
            target,
            false,
            timeout_at,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_detached_child_promise_for_run_with_version(
        &self,
        run_id: &str,
        child_id: &str,
        parent_id: &str,
        fn_name: &str,
        version: Option<&str>,
        param: Value,
        args: &ArgsDigest,
        target: Option<&str>,
    ) -> Result<DurablePromise> {
        self.create_child_promise_inner(
            Some(run_id),
            child_id,
            parent_id,
            fn_name,
            version,
            param,
            args,
            target,
            true,
            i64::MAX,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_child_promise_inner(
        &self,
        run_id: Option<&str>,
        child_id: &str,
        parent_id: &str,
        fn_name: &str,
        version: Option<&str>,
        param: Value,
        args: &ArgsDigest,
        target: Option<&str>,
        detached: bool,
        timeout_at: i64,
    ) -> Result<DurablePromise> {
        use crate::promises::CreateOptions;
        let mut tags = std::collections::HashMap::new();
        tags.insert("workflow:fn".to_owned(), fn_name.to_owned());
        if let Some(version) = version {
            tags.insert(
                crate::wire::FUNCTION_VERSION_TAG.to_owned(),
                version.to_owned(),
            );
        }
        if let Some(target) = target {
            tags.insert("workflow:target".to_owned(), target.to_owned());
        }
        tags.insert("workflow:branch".to_owned(), parent_id.to_owned());
        if detached {
            tags.insert("workflow:scope".to_owned(), "global".to_owned());
        } else {
            tags.insert("workflow:parent".to_owned(), parent_id.to_owned());
        }
        tags.insert(ARGS_TAG.to_owned(), args.to_string());
        if let Some(run_id) = run_id {
            tags.insert(RUN_TAG.to_owned(), run_id.to_owned());
        }

        let opts = CreateOptions::new(child_id, timeout_at)
            .param(param)
            .tags(tags);
        let promises = crate::promises::PromiseClient::new(self.transport.clone());
        let (promise, _handle) = promises.create(opts).await?;
        Ok(promise)
    }

    /// Suspend the parent task waiting for one or more child promises.
    ///
    /// The server will re-deliver an `execute` message to the worker once
    /// every awaited promise in `awaited_ids` settles.
    ///
    /// Returns `Ok(true)` when the server actually suspended the task (status 200).
    /// Returns `Ok(false)` when the server responded with 300 (should-resume
    /// immediately, at least one child has already settled).
    pub async fn suspend_task(
        &self,
        task_id: &str,
        task_version: i32,
        awaited_ids: &[String],
    ) -> Result<bool> {
        use crate::wire::{PromiseRegisterCallbackData, RegisterCallbackAction, TaskSuspendData};

        let actions: Vec<serde_json::Value> = awaited_ids
            .iter()
            .map(|awaited| {
                let action = RegisterCallbackAction {
                    kind: "promise.register_callback",
                    head: self.transport.make_head(),
                    data: PromiseRegisterCallbackData {
                        awaiter: task_id.to_owned(),
                        awaited: awaited.clone(),
                    },
                };
                serde_json::to_value(&action).expect("serialization cannot fail")
            })
            .collect();

        let data = TaskSuspendData {
            id: task_id,
            version: task_version,
            actions,
        };

        match self.transport.send("task.suspend", &data).await {
            Ok(resp) => {
                if !resp.data.is_object() {
                    return Err(malformed_reply("task.suspend reply data is not an object"));
                }
                Ok(resp.head.status != 300)
            }
            Err(ClientError::ServerError { code: 300, .. }) => Ok(false),
            Err(e) => Err(crate::promises::TaskLease::new(task_id, task_version).classify(e)),
        }
    }
}
