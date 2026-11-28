use async_nats::jetstream::{context::GetStreamError, stream::InfoError};
use tracing::{info, warn};
use trogon_nats::jetstream::{
    JetStreamContext, JetStreamDeleteStream, JetStreamGetStream, JetStreamGetStreamInfo, ProvisionedStreamField,
    is_get_stream_not_found,
};

use crate::acp_prefix::AcpPrefix;
use crate::nats::{AcpStream, AcpSubjectNamespace};

#[derive(Debug, thiserror::Error)]
pub enum ProvisionError<Source> {
    #[error("could not inspect stream {stream}")]
    Inspect {
        stream: String,
        #[source]
        source: GetStreamError,
    },
    #[error("could not read configuration for stream {stream}")]
    Info {
        stream: String,
        #[source]
        source: InfoError,
    },
    #[error("stream {stream} has no exclusive subject ownership for ACP prefix {}", .prefix.as_str())]
    OwnershipMismatch { stream: String, prefix: AcpPrefix },
    #[error("could not recreate stream {stream} to change its retention")]
    Recreate {
        stream: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("stream provisioning failed for {stream}")]
    Reconcile {
        stream: String,
        #[source]
        source: Source,
    },
}

pub async fn provision_streams<J>(
    js: &J,
    prefix: &AcpPrefix,
) -> Result<(), ProvisionError<<J as JetStreamContext>::Error>>
where
    J: JetStreamContext + JetStreamDeleteStream + JetStreamGetStream<Error = GetStreamError>,
    <J as JetStreamGetStream>::Stream: JetStreamGetStreamInfo,
{
    provision_selected_streams(js, prefix, AcpStream::ALL).await
}

/// Creates or reconciles only the given streams, in order. Every existing
/// stream's ownership is checked before any write, and the first failure stops.
pub async fn provision_selected_streams<J>(
    js: &J,
    prefix: &AcpPrefix,
    streams: impl IntoIterator<Item = AcpStream>,
) -> Result<(), ProvisionError<<J as JetStreamContext>::Error>>
where
    J: JetStreamContext + JetStreamDeleteStream + JetStreamGetStream<Error = GetStreamError>,
    <J as JetStreamGetStream>::Stream: JetStreamGetStreamInfo,
{
    let configs: Vec<_> = streams.into_iter().map(|stream| stream.config(prefix)).collect();
    let namespace = AcpSubjectNamespace::new(prefix);
    let mut recreate = Vec::new();
    // Stream names normalize distinct prefixes, so check every owner before any write.
    for config in &configs {
        let current = match js.get_stream(&config.name).await {
            Ok(current) => current,
            Err(source) if is_get_stream_not_found(&source) => continue,
            Err(source) => {
                return Err(ProvisionError::Inspect {
                    stream: config.name.clone(),
                    source,
                });
            }
        };
        let info = current.get_info().await.map_err(|source| ProvisionError::Info {
            stream: config.name.clone(),
            source,
        })?;
        if info.config.subjects.is_empty() || !info.config.subjects.iter().all(|subject| namespace.contains(subject)) {
            return Err(ProvisionError::OwnershipMismatch {
                stream: config.name.clone(),
                prefix: prefix.clone(),
            });
        }
        if info.config.retention != config.retention {
            recreate.push(config.name.clone());
        }
    }
    // NATS cannot change a stream's retention in place, so a stream provisioned
    // with another one (COMMANDS before it became a work queue, ADR#0100) is
    // recreated, dropping what it holds.
    for stream in recreate {
        warn!(%stream, "Recreating the stream to change its retention");
        js.delete_stream(&stream)
            .await
            .map_err(|source| ProvisionError::Recreate {
                stream,
                source: Box::new(source),
            })?;
    }
    for config in configs {
        let name = config.name.clone();
        let owned = js
            .create_or_reconcile_stream_if_owned(config, &[ProvisionedStreamField::Subjects], namespace.as_str())
            .await
            .map_err(|source| ProvisionError::Reconcile {
                stream: name.clone(),
                source,
            })?;
        if !owned {
            return Err(ProvisionError::OwnershipMismatch {
                stream: name,
                prefix: prefix.clone(),
            });
        }
        info!(stream = %name, "Provisioned JetStream stream");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
