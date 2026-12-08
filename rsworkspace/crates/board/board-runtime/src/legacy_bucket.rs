//! Read-only access to retired KV buckets. Event streams own the state now; these buckets are
//! read only to backfill a stream once and are never created or written.

use anyhow::Result;
use async_nats::jetstream::{self, ErrorCode, context::GetStreamErrorKind, kv};

/// Opens an existing bucket, or returns `None` when the deployment never created it.
pub(crate) async fn open(js: &jetstream::Context, bucket: &str) -> Result<Option<kv::Store>> {
    match js.get_stream(format!("KV_{bucket}")).await {
        Ok(_) => Ok(Some(js.get_key_value(bucket).await?)),
        Err(error)
            if matches!(
                error.kind(),
                GetStreamErrorKind::JetStream(source) if source.error_code() == ErrorCode::STREAM_NOT_FOUND
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}
