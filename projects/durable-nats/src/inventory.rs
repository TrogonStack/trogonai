//! Stream retained origin heads without building a list of KV keys.
use async_nats::jetstream::kv::{Entry, Operation, Store};
use futures::TryStreamExt;

use crate::store::{load_state_at_key, valid_origin_key, OriginState};

async fn decode(kv: &Store, entry: &Entry) -> anyhow::Result<OriginState> {
    if crate::state_blob::parse_manifest(&entry.value)?.is_none() {
        let state: OriginState = serde_json::from_slice(&entry.value)?;
        anyhow::ensure!(
            valid_origin_key(&state.origin, &entry.key),
            "origin head key mismatch"
        );
        if state.origin.len() <= 1024 {
            return Ok(state);
        }
    }
    // Resolve chunk manifests and reject ambiguous legacy/hashed heads.
    Ok(load_state_at_key(kv, &entry.key)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing origin head during inventory"))?
        .0)
}

/// Continue past corrupt roots so recovery can service healthy origins. A caller
/// deciding whether the deployment is idle must discard a failed scan.
pub async fn scan(kv: &Store, mut observe: impl FnMut(&OriginState)) -> anyhow::Result<()> {
    if kv.stream.get_info().await?.state.messages == 0 {
        return Ok(());
    }
    let mut entries = kv.watch_with_history(">").await?;
    let mut failure = None;
    loop {
        let entry = match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            entries.try_next(),
        )
        .await
        {
            Ok(entry) => entry?.ok_or_else(|| {
                anyhow::anyhow!("KV inventory ended before reaching the current state")
            })?,
            Err(_) if kv.stream.get_info().await?.state.messages == 0 => {
                // The stream may have become empty after the initial check
                // and before the history consumer was created.
                return failure.map_or(Ok(()), Err);
            }
            Err(error) => return Err(error.into()),
        };
        if entry.operation == Operation::Put && !crate::constants::is_reserved_key(&entry.key) {
            match decode(kv, &entry).await {
                Ok(state) => observe(&state),
                Err(error) => failure = Some(error),
            }
        }
        if entry.seen_current {
            return failure.map_or(Ok(()), Err);
        }
    }
}
