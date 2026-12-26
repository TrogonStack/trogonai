use anyhow::Result;
use async_nats::jetstream::kv;
use tokio::sync::watch;

use super::{Entry, Key, constants::REFRESH_EVERY_MS, entry, keys_under};
use crate::{Store, caller::Caller, tasks::ClaimNext};
use board_domain::board::Principal;

#[derive(Clone, Debug)]
enum Signal {
    Waiting(Entry),
    Won { at_ms: u64 },
}

/// Tells readers that a claim call is waiting for work, until it wins or ends.
///
/// Writes happen on a task of their own, so a slow or broken bucket cannot hold up the claim. That
/// task ends with the call.
pub(crate) struct PresenceSignal<'a> {
    store: &'a Store,
    request: &'a ClaimNext,
    key: Key,
    signals: Option<watch::Sender<Option<Signal>>>,
    written_at_ms: Option<u64>,
}

impl<'a> PresenceSignal<'a> {
    pub(crate) fn new(store: &'a Store, board: &str, request: &'a ClaimNext, claim: &str) -> Result<Self> {
        Ok(Self {
            store,
            request,
            key: Key::new(board, request, claim)?,
            signals: None,
            written_at_ms: None,
        })
    }

    pub(crate) fn waiting(&mut self, caller: &Caller, now_ms: u64) {
        if !refresh_due(self.written_at_ms, now_ms) {
            return;
        }
        self.written_at_ms = Some(now_ms);
        let is_workload = matches!(caller.access.principal, Principal::Workload(_));
        let entry = Entry::new(self.request, caller.actor_profile(), is_workload, now_ms);
        self.send(Signal::Waiting(entry));
    }

    pub(crate) fn won(&mut self, now_ms: u64) {
        self.send(Signal::Won { at_ms: now_ms });
    }

    fn send(&mut self, signal: Signal) {
        let signals = self.signals.get_or_insert_with(|| {
            let (sender, receiver) = watch::channel(None);
            tokio::spawn(publish(self.store.clone(), self.key.clone(), receiver));
            sender
        });
        signals.send_replace(Some(signal));
    }
}

fn refresh_due(written_at_ms: Option<u64>, now_ms: u64) -> bool {
    written_at_ms.is_none_or(|written| now_ms.saturating_sub(written) >= REFRESH_EVERY_MS)
}

async fn publish(store: Store, key: Key, mut signals: watch::Receiver<Option<Signal>>) {
    let mut writer = Writer {
        store,
        key,
        replaced_previous: false,
        written: None,
    };
    let result = loop {
        if signals.changed().await.is_err() {
            break writer.ended().await;
        }
        let signal = signals.borrow_and_update().clone();
        match signal {
            Some(Signal::Waiting(entry)) => {
                if let Err(error) = writer.waiting(entry).await {
                    tracing::warn!(%error, "could not record that an agent is waiting for work");
                }
            }
            Some(Signal::Won { at_ms }) => break writer.won(at_ms).await,
            None => {}
        }
    };
    if let Err(error) = result {
        tracing::warn!(%error, "could not settle the presence of an agent that stopped waiting");
    }
}

struct Writer {
    store: Store,
    key: Key,
    replaced_previous: bool,
    written: Option<(u64, Entry)>,
}

impl Writer {
    async fn waiting(&mut self, entry: Entry) -> Result<()> {
        let bucket = self.store.presence_bucket().await?;
        let value = serde_json::to_vec(&entry)?.into();
        let revision = bucket.put(self.key.to_string(), value).await?;
        let now_ms = entry.seen_at_ms;
        self.written = Some((revision, entry));
        self.replace_ended_call(now_ms).await
    }

    async fn won(&mut self, now_ms: u64) -> Result<()> {
        let bucket = self.store.presence_bucket().await?;
        bucket.delete(self.key.to_string()).await?;
        self.replace_ended_call(now_ms).await
    }

    /// Leaves the entry to cover the gap before the agent's next poll, and marks it so that the poll
    /// can replace it.
    async fn ended(&mut self) -> Result<()> {
        let Some((revision, mut entry)) = self.written.take() else {
            return Ok(());
        };
        entry.waiting = false;
        let value = serde_json::to_vec(&entry)?.into();
        let bucket = self.store.presence_bucket().await?;
        match bucket.update(self.key.to_string(), value, revision).await {
            Ok(_) => Ok(()),
            // A retry with the same claim key has written since, and knows better.
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Takes the place of one ended call for the same work. Workers use a new claim key for each
    /// poll, so without this the previous poll would show an agent as available after it won a task.
    /// Replacing only one, once, and never an open call keeps the entries of the actor's other workers.
    async fn replace_ended_call(&mut self, now_ms: u64) -> Result<()> {
        if std::mem::replace(&mut self.replaced_previous, true) {
            return Ok(());
        }
        let bucket = self.store.presence_bucket().await?;
        for claim in keys_under(bucket, &self.key.request).await? {
            if claim == self.key.claim {
                continue;
            }
            let key = self.key.sibling(&claim).to_string();
            let Some((revision, ended)) = entry(bucket, &key).await? else {
                continue;
            };
            if ended.waiting || !ended.is_available_at(now_ms) {
                continue;
            }
            match bucket.delete_expect_revision(&key, Some(revision)).await {
                Ok(()) => return Ok(()),
                Err(error) => tracing::debug!(%error, "another call replaced this presence entry first"),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
