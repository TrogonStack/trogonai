//! Replay has no live worker, HTTP client or broker connection. The only
//! transport available to both the SDK and guest host reads the capture.
use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use durable_nats_sdk::codec;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::durable::ChildIdentity;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::replay::{replay, ReplayOutcome};
use durable_nats_sdk::worker::Registry;
use serde::Serialize;

use crate::host::{Guest, JOURNAL_TAG};
use crate::{
    Batch, BatchEntry, Capture, HttpPolicy, Limits, ModuleCache, ModuleHash, Runtime, MODULE_TAG,
};

const DEBUG_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outcome {
    Match,
    ReproducedFailure,
    Frontier {
        position: String,
    },
    Diverged {
        position: String,
        expected: String,
        observed: String,
    },
    NewEffect {
        position: String,
        observed: String,
    },
    ResultMismatch,
    DigestMismatch,
    LimitsExceeded,
    InsufficientHistory,
    Corrupt,
    DebuggerError,
}

impl Outcome {
    pub fn reproduced(&self) -> bool {
        matches!(
            self,
            Self::Match | Self::ReproducedFailure | Self::Frontier { .. }
        )
    }
}

/// Local engine diagnostics only. Never copy rejection text from the capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineFailure {
    FuelExhausted,
    MemoryLimit,
    Instantiation,
    Trap,
}

#[derive(Debug, Serialize)]
pub struct Attempt {
    pub digest: String,
    pub outcome: Outcome,
    pub runtime: Option<Runtime>,
    pub fuel_used: Option<u64>,
    pub engine_failure: Option<EngineFailure>,
    pub debug: String,
    pub local_reads: usize,
    pub unused_values: usize,
    pub denied_writes: usize,
    pub denied_subscriptions: usize,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub recorded_digest: String,
    pub recorded_runtime: Option<Runtime>,
    pub engine_changed: Option<bool>,
    pub original: Attempt,
    pub patch: Option<Attempt>,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Recorded module {}", self.recorded_digest)?;
        match &self.recorded_runtime {
            Some(runtime) => writeln!(f, "At start {runtime}")?,
            None => writeln!(f, "Runtime unknown at start, using local defaults")?,
        }
        if self.engine_changed == Some(true) {
            writeln!(f, "Wasmtime version changed since start")?;
        }
        for (label, attempt) in [
            ("Original", Some(&self.original)),
            ("Patch", self.patch.as_ref()),
        ] {
            if let Some(attempt) = attempt {
                writeln!(f, "{label} {}  {:?}", attempt.digest, attempt.outcome)?;
                if let Some(runtime) = &attempt.runtime {
                    writeln!(f, "Replay {runtime}")?;
                }
                if let Some(fuel) = attempt.fuel_used {
                    writeln!(f, "Fuel used {fuel}")?;
                }
                if let Some(failure) = attempt.engine_failure {
                    writeln!(f, "Replay engine failure {failure:?}")?;
                }
                if attempt.unused_values > 0 {
                    writeln!(f, "Unused clock or random values {}", attempt.unused_values)?;
                }
                if !attempt.debug.is_empty() {
                    writeln!(f, "Debug {:?}", attempt.debug)?;
                }
            }
        }
        Ok(())
    }
}

fn name(identity: ChildIdentity) -> String {
    match identity {
        ChildIdentity::Function(name) => name,
        other => other.to_string(),
    }
}

fn difference(position: String, expected: ChildIdentity, observed: ChildIdentity) -> Outcome {
    Outcome::Diverged {
        position,
        expected: name(expected),
        observed: name(observed),
    }
}

// SDK replay already tracks coarse calls. Preserve the first discrepancy
// detected inside a batch before the SDK checks for unconsumed children.
pub(crate) struct Playback {
    pub patched: bool,
    root: String,
    tail: Batch,
    consumed: AtomicUsize,
    versions: BTreeSet<String>,
    used_versions: Mutex<BTreeSet<String>>,
    debug: Mutex<String>,
    fuel_used: Mutex<Option<u64>>,
    engine_failure: Mutex<Option<EngineFailure>>,
    stop: Mutex<Option<Outcome>>,
}

impl Playback {
    pub(crate) fn engine_failure(&self, failure: EngineFailure) {
        *self.engine_failure.lock().unwrap() = Some(failure);
    }

    fn stop(&self, outcome: Outcome) -> ClientError {
        self.stop.lock().unwrap().get_or_insert(outcome);
        ClientError::ReplayStopped
    }

    pub fn insufficient(&self) -> ClientError {
        self.stop(Outcome::InsufficientHistory)
    }

    pub fn consumed_value(&self) {
        self.consumed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn new_effect(&self, position: String, observed: String) -> ClientError {
        if self.patched {
            self.stop(Outcome::NewEffect { position, observed })
        } else {
            self.insufficient()
        }
    }

    pub fn version(&self, change: &str) -> Result<()> {
        if !self.versions.contains(change) {
            return Err(
                self.new_effect(format!("{}/version/{change}", self.root), "version".into())
            );
        }
        self.used_versions.lock().unwrap().insert(change.into());
        Ok(())
    }

    pub fn tail_entry(&self, index: usize, found: ChildIdentity) -> Result<BatchEntry> {
        if let Some(entry) = self.tail.get(index) {
            if entry.identity() == found {
                self.consumed_value();
                return Ok(*entry);
            }
            return Err(self.stop(difference(
                format!("{}#journal/{index}", self.root),
                entry.identity(),
                found,
            )));
        }
        Err(if self.patched {
            self.stop(difference(
                format!("{}#journal/{index}", self.root),
                ChildIdentity::Returned,
                found,
            ))
        } else {
            self.insufficient()
        })
    }

    pub fn check_tail(&self, index: usize, found: ChildIdentity) -> Result<()> {
        if let Some(entry) = self.tail.get(index) {
            return Err(self.stop(difference(
                format!("{}#journal/{index}", self.root),
                entry.identity(),
                found,
            )));
        }
        Ok(())
    }

    pub async fn finish(&self, ctx: &Context, consumed: usize) -> Result<()> {
        let next = ctx.peek_next().await;
        if let Some(stored) = next.stored {
            if let Some(entry) = Batch::of_promise(&stored)?.get(consumed) {
                return Err(self.stop(difference(
                    format!("{}#journal/{consumed}", stored.id),
                    entry.identity(),
                    ChildIdentity::Returned,
                )));
            }
            return Ok(()); // The SDK reports the first unconsumed child.
        }
        self.check_tail(consumed, ChildIdentity::Returned)?;
        if let Some(change) = self
            .versions
            .difference(&self.used_versions.lock().unwrap())
            .next()
        {
            return Err(self.stop(Outcome::Diverged {
                position: format!("{}/version/{change}", self.root),
                expected: "version".into(),
                observed: "returned".into(),
            }));
        }
        Ok(())
    }

    pub fn debug_budget(&self, len: i32) -> Option<i32> {
        let remaining = DEBUG_BYTES - self.debug.lock().unwrap().len();
        (len > 0 && remaining > 0).then(|| len.min(remaining as i32))
    }

    pub fn debug(&self, text: &str) {
        self.debug.lock().unwrap().push_str(text);
    }
}

impl Capture {
    /// Only a verified original that reproduces the recorded outcome or
    /// reaches a pending frontier permits a patched comparison.
    pub async fn replay(&self, original: &[u8], patch: Option<&[u8]>) -> Report {
        let recorded_digest = self.root.tags[MODULE_TAG].clone();
        let original = self.attempt(original, false).await;
        let patch = match patch {
            Some(bytes) if original.outcome.reproduced() => Some(self.attempt(bytes, true).await),
            _ => None,
        };
        Report {
            recorded_digest,
            recorded_runtime: self.runtime.clone(),
            engine_changed: self
                .runtime
                .as_ref()
                .map(|r| r.wasmtime != wasmtime_environ::VERSION),
            original,
            patch,
        }
    }

    async fn attempt(&self, bytes: &[u8], patched: bool) -> Attempt {
        let mut attempt = Attempt {
            digest: ModuleHash::of(bytes).to_string(),
            outcome: Outcome::DebuggerError,
            runtime: None,
            fuel_used: None,
            engine_failure: None,
            debug: String::new(),
            local_reads: 0,
            unused_values: 0,
            denied_writes: 0,
            denied_subscriptions: 0,
        };
        if !patched && self.root.tags[MODULE_TAG] != attempt.digest {
            attempt.outcome = Outcome::DigestMismatch;
            return attempt;
        }
        let (limits, request_cap) = match &self.runtime {
            Some(recorded) => {
                let Some(settings) = recorded.replay_limits() else {
                    attempt.outcome = Outcome::LimitsExceeded;
                    return attempt;
                };
                settings
            }
            None => (Limits::default(), HttpPolicy::default().request_limit()),
        };
        let Ok(cache) = ModuleCache::new() else {
            return attempt;
        };
        let Ok((_, module)) = cache.load_guest(bytes) else {
            return attempt;
        };
        let runtime = Runtime::current(&module, limits, request_cap);
        if !patched
            && self
                .runtime
                .as_ref()
                .is_some_and(|r| r.host != runtime.host)
        {
            attempt.outcome = Outcome::Corrupt;
            return attempt;
        }
        attempt.runtime = Some(runtime);
        let Ok(tail) = self.tail() else {
            attempt.outcome = Outcome::Corrupt;
            return attempt;
        };
        let marked = match self.root.tags.get(JOURNAL_TAG).map(String::as_str) {
            Some("1") => true,
            None => false,
            _ => {
                attempt.outcome = Outcome::InsufficientHistory;
                return attempt;
            }
        };
        let values = self.children.iter().try_fold(tail.len(), |total, child| {
            Batch::of_promise(child).map(|batch| total + batch.len())
        });
        let Ok(total) = values else {
            attempt.outcome = Outcome::Corrupt;
            return attempt;
        };
        let playback = Arc::new(Playback {
            consumed: AtomicUsize::new(0),
            patched,
            root: self.root.id.clone(),
            tail,
            used_versions: Mutex::default(),
            versions: self
                .references
                .iter()
                .filter_map(|p| p.tags.get("workflow:version").cloned())
                .collect(),
            debug: Mutex::default(),
            fuel_used: Mutex::default(),
            engine_failure: Mutex::default(),
            stop: Mutex::default(),
        });
        let (transport, counters) = self.transport();
        let mut registry = Registry::new();
        let session = playback.clone();
        let local = transport.clone();
        registry.register(&self.root.tags["workflow:fn"], move |ctx, args| {
            let (cache, module) = (cache.clone(), module.clone());
            let transport = local.clone();
            let playback = session.clone();
            async move {
                let guest = Guest {
                    cache: &cache,
                    module: &module,
                    limits,
                    request_cap,
                    transport,
                    marked,
                    playback: Some(playback.clone()),
                };
                match guest.execute(ctx, args).await {
                    Ok(execution) => {
                        *playback.fuel_used.lock().unwrap() = Some(execution.fuel_used.get());
                        codec::encode(&execution.output)
                    }
                    Err(ClientError::Nondeterminism {
                        child_id,
                        expected,
                        found,
                    }) => Err(playback.stop(difference(child_id, expected, found))),
                    Err(e) => Err(e),
                }
            }
        });
        let report = replay(transport, &registry, &self.root.id).await;
        attempt.engine_failure = *playback.engine_failure.lock().unwrap();
        attempt.fuel_used = *playback.fuel_used.lock().unwrap();
        attempt.debug = std::mem::take(&mut *playback.debug.lock().unwrap());
        attempt.local_reads = counters.reads();
        attempt.unused_values = total.saturating_sub(playback.consumed.load(Ordering::Relaxed));
        attempt.denied_writes = counters.denied_writes();
        attempt.denied_subscriptions = counters.denied_subscriptions();
        if attempt.denied_writes + attempt.denied_subscriptions != 0 {
            return attempt;
        }
        let Ok(report) = report else { return attempt };
        attempt.outcome =
            playback
                .stop
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| match report.outcome {
                    ReplayOutcome::Completed {
                        matches_stored: Some(true),
                        ..
                    } => Outcome::Match,
                    ReplayOutcome::Failed {
                        matches_stored: Some(true),
                        ..
                    } => Outcome::ReproducedFailure,
                    ReplayOutcome::Completed {
                        matches_stored: None,
                        ..
                    } => Outcome::InsufficientHistory,
                    ReplayOutcome::Completed { .. } => Outcome::ResultMismatch,
                    ReplayOutcome::Failed { .. } => Outcome::DebuggerError,
                    ReplayOutcome::Frontier { child_id } if self.root.is_pending() => {
                        Outcome::Frontier { position: child_id }
                    }
                    ReplayOutcome::Frontier { .. } | ReplayOutcome::Corrupt { .. } => {
                        Outcome::Corrupt
                    }
                    ReplayOutcome::Diverged {
                        child_id,
                        expected,
                        found,
                    } => difference(child_id, expected, found),
                    ReplayOutcome::NewEffect { .. } => Outcome::InsufficientHistory,
                });
        attempt
    }
}
