//! Remembers outcomes by idempotency key, so a repeated request types once.
//!
//! The ledger is in process: a worker restart forgets it, and a second worker
//! instance does not share it. Within one process a repeat of a key whose
//! outcome is final returns it, and a repeat that arrives while the first is
//! still running waits for it. An outcome that is not final (a refusal before
//! anything was typed) is not kept, so the same key may be tried again. Entries
//! expire after the TTL.
//!
//! The service claims an attempt before it asks, so a restart between the
//! claim and the reply is the only way a key reaches a worker twice; durable
//! recording across workers needs a NATS KV bucket and is a follow-up.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::OnceCell;

use crate::failure::FillFailure;

/// The most keys the ledger holds before it drops the oldest.
const MAX_ENTRIES: usize = 4096;

type Outcome = Result<(), FillFailure>;

struct Entry {
    cell: Arc<OnceCell<Outcome>>,
    created: Instant,
}

/// An in-process, expiring record of outcomes by key.
pub struct Ledger {
    ttl: Duration,
    entries: Mutex<HashMap<String, Entry>>,
}

impl Ledger {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs `work` once per key. A repeat returns the first outcome, or waits
    /// for it when the first is still running.
    pub async fn once<F>(&self, key: &str, work: F) -> Outcome
    where
        F: Future<Output = Outcome>,
    {
        let cell = {
            let mut entries = self.lock();
            let now = Instant::now();
            entries.retain(|_, entry| now.duration_since(entry.created) < self.ttl);
            if entries.len() >= MAX_ENTRIES
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.created)
                    .map(|(key, _)| key.clone())
            {
                entries.remove(&oldest);
            }
            entries
                .entry(key.to_owned())
                .or_insert_with(|| Entry {
                    cell: Arc::new(OnceCell::new()),
                    created: now,
                })
                .cell
                .clone()
        };
        let outcome = cell.get_or_init(|| work).await.clone();
        if let Err(failure) = &outcome
            && !failure.is_final()
        {
            let mut entries = self.lock();
            if entries.get(key).is_some_and(|entry| Arc::ptr_eq(&entry.cell, &cell)) {
                entries.remove(key);
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn a_final_outcome_is_returned_to_a_repeat_without_running_again() {
        let ledger = Ledger::new(Duration::from_secs(60));
        let runs = AtomicUsize::new(0);
        for _ in 0..3 {
            let outcome = ledger
                .once("k", async {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Err(FillFailure::CredentialsRejected)
                })
                .await;
            assert_eq!(outcome, Err(FillFailure::CredentialsRejected));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_refusal_before_typing_may_be_tried_again() {
        let ledger = Ledger::new(Duration::from_secs(60));
        let runs = AtomicUsize::new(0);
        let first = ledger
            .once("k", async {
                runs.fetch_add(1, Ordering::SeqCst);
                Err(FillFailure::UnknownSession)
            })
            .await;
        assert_eq!(first, Err(FillFailure::UnknownSession));
        let second = ledger
            .once("k", async {
                runs.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await;
        assert_eq!(second, Ok(()));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_concurrent_repeat_waits_for_the_first() {
        let ledger = Arc::new(Ledger::new(Duration::from_secs(60)));
        let runs = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let (ledger, runs) = (ledger.clone(), runs.clone());
            tasks.push(tokio::spawn(async move {
                ledger
                    .once("k", async {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Ok(())
                    })
                    .await
            }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap(), Ok(()));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_entry_expires_after_the_ttl() {
        let ledger = Ledger::new(Duration::from_millis(20));
        let runs = AtomicUsize::new(0);
        for _ in 0..2 {
            let _ = ledger
                .once("k", async {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await;
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }
}
