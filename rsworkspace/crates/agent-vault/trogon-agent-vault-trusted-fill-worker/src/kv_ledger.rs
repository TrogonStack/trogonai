//! The idempotency ledger every worker shares, in a NATS KV bucket.
//!
//! A worker claims a key with a KV create, which fails when the key exists, so
//! of two workers racing on one key exactly one is told to type. The claim is
//! replaced by the final outcome when the fill ends. A repeat of the key reads
//! that outcome and returns it, so a restart or a second worker types nothing.
//!
//! - A refusal before anything was typed is not final: the claim is deleted so
//!   the same key may be tried again.
//! - A claim whose worker died is never taken over. A repeat that finds a claim
//!   older than the grace period gets a typed failure ("interrupted"), because
//!   the form may already be half typed and a retry could type twice.
//! - A repeat that finds a younger claim waits for its outcome.
//! - If the ledger cannot be reached the fill is refused before anything is
//!   typed: a fill that cannot be recorded is not started.
//!
//! Keys are hashed, so an idempotency key never has to be a valid KV key and
//! the bucket holds no text a request chose.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_nats::jetstream::{self, kv};
use bytes::Bytes;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::time::{Instant, sleep};
use trogon_decider_nats::{EnsureBucketError, ensure_bucket};

use crate::failure::FillFailure;
use crate::ledger::{FillLedger, Outcome};

/// The bucket the ledger lives in.
pub const LEDGER_BUCKET: &str = "AGENT_VAULT_TRUSTED_FILL_LEDGER";
/// How long an entry is kept, claim or outcome. A repeat of a key older than
/// this types again, so it must outlive any retry of an attempt.
pub const DEFAULT_LEDGER_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How old an unfinished claim may be before it is reported as interrupted. It
/// must exceed the longest fill, which several command timeouts and the settle
/// time bound.
pub const DEFAULT_IN_PROGRESS_GRACE: Duration = Duration::from_secs(5 * 60);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Attempts to write an entry before the worker gives up and leaves the claim.
const WRITE_ATTEMPTS: u32 = 3;

/// Why the bucket could not be opened.
#[derive(Debug, thiserror::Error)]
#[error("could not open the trusted-fill ledger bucket '{LEDGER_BUCKET}': {0}")]
pub struct KvLedgerError(#[source] EnsureBucketError);

/// What an entry says. It holds no request data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Entry {
    /// A worker is typing, or died while typing.
    Claimed {
        at: u64,
    },
    Done,
    CredentialsRejected,
    SiteUnreachable,
    Incomplete {
        detail: String,
    },
}

impl Entry {
    fn recorded(outcome: &Outcome) -> Option<Self> {
        match outcome {
            Ok(()) => Some(Self::Done),
            Err(FillFailure::CredentialsRejected) => Some(Self::CredentialsRejected),
            Err(FillFailure::SiteUnreachable) => Some(Self::SiteUnreachable),
            Err(FillFailure::Incomplete(detail)) => Some(Self::Incomplete { detail: detail.clone() }),
            Err(_) => None,
        }
    }

    fn outcome(self) -> Option<Outcome> {
        match self {
            Self::Claimed { .. } => None,
            Self::Done => Some(Ok(())),
            Self::CredentialsRejected => Some(Err(FillFailure::CredentialsRejected)),
            Self::SiteUnreachable => Some(Err(FillFailure::SiteUnreachable)),
            Self::Incomplete { detail } => Some(Err(FillFailure::Incomplete(detail))),
        }
    }

    fn encode(&self) -> Option<Bytes> {
        serde_json::to_vec(self).ok().map(Bytes::from)
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The KV key of an idempotency key: its SHA-256 in hex.
pub fn ledger_key(idempotency_key: &str) -> String {
    format!("fill.{}", hex::encode(Sha256::digest(idempotency_key.as_bytes())))
}

/// A ledger in a NATS KV bucket, shared by every worker on the bucket.
#[derive(Clone)]
pub struct KvLedger {
    store: kv::Store,
    grace: Duration,
    poll: Duration,
}

impl KvLedger {
    /// Opens the bucket, creating it with `ttl` when it is missing.
    pub async fn open(js: &jetstream::Context, ttl: Duration) -> Result<Self, KvLedgerError> {
        let store = ensure_bucket(
            js,
            kv::Config {
                bucket: LEDGER_BUCKET.to_owned(),
                description: "Outcomes of Agent Vault trusted-fill requests by idempotency key".to_owned(),
                history: 1,
                max_age: ttl,
                ..Default::default()
            },
        )
        .await
        .map_err(KvLedgerError)?;
        Ok(Self {
            store,
            grace: DEFAULT_IN_PROGRESS_GRACE,
            poll: DEFAULT_POLL_INTERVAL,
        })
    }

    /// How old an unfinished claim may be before it is reported as interrupted.
    #[must_use]
    pub fn with_in_progress_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    #[must_use]
    pub fn with_poll_interval(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }

    async fn run(&self, key: &str, work: BoxFuture<'_, Outcome>) -> Outcome {
        let kv_key = ledger_key(key);
        let claim = Entry::Claimed { at: now_secs() }
            .encode()
            .ok_or(FillFailure::LedgerUnavailable)?;
        let deadline = Instant::now() + self.grace + self.poll * 4;
        loop {
            match self.store.create(&kv_key, claim.clone()).await {
                Ok(revision) => return self.perform(&kv_key, revision, work).await,
                Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {}
                Err(error) => {
                    tracing::warn!(%error, "the trusted-fill ledger could not record a claim");
                    return Err(FillFailure::LedgerUnavailable);
                }
            }
            match self.store.entry(&kv_key).await {
                Ok(Some(entry)) if entry.operation == kv::Operation::Put => {
                    match serde_json::from_slice::<Entry>(&entry.value) {
                        Ok(Entry::Claimed { at }) => {
                            let age = Duration::from_secs(now_secs().saturating_sub(at));
                            if age > self.grace || Instant::now() >= deadline {
                                return Err(FillFailure::Incomplete(
                                    "an earlier attempt with this key started and did not record an outcome".to_owned(),
                                ));
                            }
                            sleep(self.poll).await;
                        }
                        Ok(recorded) => {
                            if let Some(outcome) = recorded.outcome() {
                                return outcome;
                            }
                        }
                        Err(_) => {
                            return Err(FillFailure::Incomplete(
                                "the ledger entry for this key could not be read".to_owned(),
                            ));
                        }
                    }
                }
                // Deleted since the create failed: the key is free again.
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "the trusted-fill ledger could not be read");
                    return Err(FillFailure::LedgerUnavailable);
                }
            }
            if Instant::now() >= deadline {
                return Err(FillFailure::LedgerUnavailable);
            }
        }
    }

    /// Runs the fill this worker claimed and records how it ended.
    async fn perform(&self, kv_key: &str, claimed: u64, work: BoxFuture<'_, Outcome>) -> Outcome {
        let outcome = work.await;
        match Entry::recorded(&outcome).and_then(|entry| entry.encode()) {
            Some(value) => {
                let mut written = false;
                for _ in 0..WRITE_ATTEMPTS {
                    if self.store.update(kv_key, value.clone(), claimed).await.is_ok() {
                        written = true;
                        break;
                    }
                }
                if !written {
                    // The claim stays, so a repeat reports an interrupted attempt rather than typing.
                    tracing::error!("the trusted-fill outcome could not be recorded; the claim is left in place");
                }
            }
            None => {
                // Nothing was typed that a retry could repeat: free the key.
                let mut freed = false;
                for _ in 0..WRITE_ATTEMPTS {
                    if self.store.delete_expect_revision(kv_key, Some(claimed)).await.is_ok() {
                        freed = true;
                        break;
                    }
                }
                if !freed {
                    tracing::warn!(
                        "a refused trusted-fill claim could not be released; a retry will wait for it to age out"
                    );
                }
            }
        }
        outcome
    }
}

impl FillLedger for KvLedger {
    fn once<'a>(&'a self, key: &'a str, work: BoxFuture<'a, Outcome>) -> BoxFuture<'a, Outcome> {
        self.run(key, work).boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_becomes_a_valid_kv_key_whatever_the_request_chose() {
        for raw in ["agent-vault:attempt:1", "a b/c*>", "\u{1F512}", &"x".repeat(256)] {
            let key = ledger_key(raw);
            assert!(key.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'), "{key}");
            assert_eq!(key.len(), "fill.".len() + 64);
        }
        assert_ne!(ledger_key("a"), ledger_key("b"));
        assert_eq!(ledger_key("a"), ledger_key("a"));
    }

    #[test]
    fn only_final_outcomes_have_an_entry() {
        assert_eq!(Entry::recorded(&Ok(())), Some(Entry::Done));
        assert_eq!(
            Entry::recorded(&Err(FillFailure::CredentialsRejected)),
            Some(Entry::CredentialsRejected)
        );
        for retryable in [
            FillFailure::UnknownSession,
            FillFailure::SecretUnavailable,
            FillFailure::LedgerUnavailable,
            FillFailure::FieldNotFound("email"),
        ] {
            assert_eq!(Entry::recorded(&Err(retryable)), None);
        }
    }

    #[test]
    fn an_entry_round_trips_to_its_outcome() {
        for outcome in [
            Ok(()),
            Err(FillFailure::CredentialsRejected),
            Err(FillFailure::SiteUnreachable),
            Err(FillFailure::Incomplete("why".to_owned())),
        ] {
            let bytes = Entry::recorded(&outcome).unwrap().encode().unwrap();
            let entry: Entry = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(entry.outcome(), Some(outcome));
        }
        assert_eq!(Entry::Claimed { at: 1 }.outcome(), None);
    }
}
