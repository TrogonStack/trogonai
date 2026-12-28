use async_nats::jetstream;
use trogon_decider_nats::{JetStreamStore, ensure_bucket, ensure_stream};

use super::profile::{validate_history, validate_snapshots};
use super::{PeerStoreConfig, PeerStoreError, PeerSubjectResolver};

pub async fn open_store(
    context: jetstream::Context,
    config: &PeerStoreConfig,
) -> Result<JetStreamStore<PeerSubjectResolver>, PeerStoreError> {
    let required_stream = config.stream_config();
    let events = ensure_stream(&context, required_stream.clone()).await?;
    validate_history(&required_stream, &events.cached_info().config)?;
    let required_snapshots = config.snapshot_config();
    let snapshots = ensure_bucket(&context, required_snapshots.clone()).await?;
    validate_snapshots(&required_snapshots, &snapshots.stream.cached_info().config)?;
    let resolver = PeerSubjectResolver::new(config.tenant().clone())?;
    Ok(JetStreamStore::builder(context, events, snapshots).with_subject_resolver(resolver))
}
