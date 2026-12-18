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
use crate::{Batch, BatchEntry, Capture, HttpPolicy, Limits, ModuleCache, ModuleHash, MODULE_TAG};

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

#[derive(Debug, Serialize)]
pub struct Attempt {
    pub digest: String,
    pub outcome: Outcome,
    pub debug: String,
    pub local_reads: usize,
    pub unused_values: usize,
    pub denied_writes: usize,
    pub denied_subscriptions: usize,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub recorded_digest: String,
    pub original: Attempt,
    pub patch: Option<Attempt>,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Recorded module {}", self.recorded_digest)?;
        for (label, attempt) in [
            ("Original", Some(&self.original)),
            ("Patch", self.patch.as_ref()),
        ] {
            if let Some(attempt) = attempt {
                writeln!(f, "{label} {}  {:?}", attempt.digest, attempt.outcome)?;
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
    stop: Mutex<Option<Outcome>>,
}

impl Playback {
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
            original,
            patch,
        }
    }

    async fn attempt(&self, bytes: &[u8], patched: bool) -> Attempt {
        let mut attempt = Attempt {
            digest: ModuleHash::of(bytes).to_string(),
            outcome: Outcome::DebuggerError,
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
        let Ok(cache) = ModuleCache::new() else {
            return attempt;
        };
        let Ok((_, module)) = cache.load_guest(bytes) else {
            return attempt;
        };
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
                    limits: Limits::default(),
                    request_cap: HttpPolicy::default().request_limit(),
                    transport,
                    marked,
                    playback: Some(playback.clone()),
                };
                match guest.execute(ctx, args).await {
                    Ok(execution) => codec::encode(&execution.output),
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
