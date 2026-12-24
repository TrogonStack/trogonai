//! A KV bucket that remembers its live keys, for a loop that lists them on every tick.
//!
//! [`kv::Store::keys`] creates a consumer for each call. This one applies only the changes since
//! the last call, and creates a consumer only when there are some.

use std::{collections::BTreeSet, str::FromStr, sync::Arc, vec};

use anyhow::{Context, Result};
use async_nats::{
    HeaderMap,
    header::NATS_MARKER_REASON,
    jetstream::{
        consumer::{DeliverPolicy, pull},
        kv,
    },
};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use tokio::sync::Mutex;
use trogon_nats::jetstream::{JetStreamKvGet, JetStreamKvKeys};

use crate::{constants::KV_OPERATION, stream_probe::next_sequence};

#[derive(Clone)]
pub(crate) struct TrackedBucket {
    bucket: Arc<kv::Store>,
    live: Arc<Mutex<LiveKeys>>,
}

#[derive(Default)]
struct LiveKeys {
    last: u64,
    keys: BTreeSet<String>,
}

impl TrackedBucket {
    pub(crate) fn new(bucket: Arc<kv::Store>) -> Self {
        Self {
            bucket,
            live: Default::default(),
        }
    }

    /// The keys that hold a value now, in order.
    pub(crate) async fn live_keys(&self) -> Result<Vec<String>> {
        let mut live = self.live.lock().await;
        let filter = format!("{}>", self.bucket.prefix);
        let from = live.last.checked_add(1).context("KV key sequence exhausted")?;
        if let Some(start_sequence) = next_sequence(&self.bucket.stream, &filter, from).await? {
            let consumer = self
                .bucket
                .stream
                .create_consumer(pull::OrderedConfig {
                    filter_subject: filter,
                    headers_only: true,
                    deliver_policy: DeliverPolicy::ByStartSequence { start_sequence },
                    ..Default::default()
                })
                .await?;
            let count = consumer.cached_info().num_pending;
            let mut messages = consumer.messages().await?;
            for _ in 0..count {
                let message = messages.next().await.context("KV key consumer ended")??;
                let key = message
                    .subject
                    .as_str()
                    .strip_prefix(&self.bucket.prefix)
                    .context("KV key outside its bucket")?;
                if removes_key(message.headers.as_ref()) {
                    live.keys.remove(key);
                } else {
                    live.keys.insert(key.to_owned());
                }
                live.last = message
                    .info()
                    .map_err(|error| anyhow::anyhow!("invalid KV key metadata: {error}"))?
                    .stream_sequence;
            }
        }
        Ok(live.keys.iter().cloned().collect())
    }
}

fn removes_key(headers: Option<&HeaderMap>) -> bool {
    let Some(headers) = headers else {
        return false;
    };
    match headers.get(KV_OPERATION) {
        Some(operation) => matches!(
            kv::Operation::from_str(operation.as_str()),
            Ok(kv::Operation::Delete | kv::Operation::Purge)
        ),
        // The server leaves a marker of its own where a key expired.
        None => headers.get(NATS_MARKER_REASON).is_some(),
    }
}

impl JetStreamKvGet for TrackedBucket {
    async fn get(&self, key: String) -> Result<Option<Bytes>, kv::EntryError> {
        self.bucket.get(key).await
    }
}

impl JetStreamKvKeys for TrackedBucket {
    type Keys = stream::Iter<vec::IntoIter<Result<String, kv::WatcherError>>>;

    async fn keys(&self) -> Result<Self::Keys, kv::HistoryError> {
        let keys = self
            .live_keys()
            .await
            .map_err(|error| kv::HistoryError::with_source(kv::HistoryErrorKind::Other, error))?;
        Ok(stream::iter(keys.into_iter().map(Ok).collect::<Vec<_>>()))
    }
}

#[cfg(test)]
mod tests;
