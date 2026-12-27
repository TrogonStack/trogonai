//! Answers trusted-fill requests on a NATS subject.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::Client;
use buffa::Message as _;
use bytes::Bytes;
use futures::StreamExt as _;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use crate::failure::FillFailure;
use crate::worker::TrustedFillWorker;

/// The queue group the workers share, so one instance answers each request.
pub const QUEUE_GROUP: &str = "agent-vault-trusted-fill-worker";
/// Requests answered at once.
pub const MAX_IN_FLIGHT: usize = 32;
/// How long admitted requests get to answer once shutdown starts.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(15);

/// Why serving could not start.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("failed to subscribe to '{subject}': {source}")]
    Subscribe {
        subject: String,
        #[source]
        source: async_nats::SubscribeError,
    },
    #[error("failed to confirm the subscription with the server: {0}")]
    Flush(#[source] async_nats::client::FlushError),
}

/// A subscription the server has confirmed: a request sent after
/// [`Server::bind`] returns reaches this worker.
pub struct Server {
    nats: Client,
    worker: Arc<TrustedFillWorker>,
    requests: async_nats::Subscriber,
}

impl Server {
    pub async fn bind(nats: Client, subject: &str, worker: Arc<TrustedFillWorker>) -> Result<Self, ServeError> {
        let requests = nats
            .queue_subscribe(subject.to_owned(), QUEUE_GROUP.to_owned())
            .await
            .map_err(|source| ServeError::Subscribe {
                subject: subject.to_owned(),
                source,
            })?;
        nats.flush().await.map_err(ServeError::Flush)?;
        Ok(Self { nats, worker, requests })
    }

    /// Serves until `shutdown` resolves, then lets admitted requests finish.
    pub async fn run(mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        let permits = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
        let mut handlers = JoinSet::new();
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                Some(finished) = handlers.join_next(), if !handlers.is_empty() => {
                    if let Err(error) = finished {
                        tracing::error!(%error, "a trusted-fill handler stopped abnormally");
                    }
                }
                message = self.requests.next() => {
                    let Some(message) = message else { break };
                    let Ok(permit) = permits.clone().acquire_owned().await else { break };
                    let (nats, worker) = (self.nats.clone(), self.worker.clone());
                    handlers.spawn(async move {
                        answer(&nats, &worker, message).await;
                        drop(permit);
                    });
                }
            }
        }
        let _ = self.requests.unsubscribe().await;
        let drain = async { while handlers.join_next().await.is_some() {} };
        if tokio::time::timeout(SHUTDOWN_DRAIN, drain).await.is_err() {
            tracing::warn!("trusted-fill requests were still running at shutdown");
        }
        let _ = self.nats.flush().await;
    }
}

async fn answer(nats: &Client, worker: &TrustedFillWorker, message: async_nats::Message) {
    let Some(reply_to) = message.reply else {
        return;
    };
    let reply = match proto::TrustedFillRequest::decode_from_slice(&message.payload) {
        Ok(request) => worker.execute(request).await,
        Err(_) => {
            let failure = FillFailure::InvalidRequest("undecodable payload".to_owned());
            proto::TrustedFillReply {
                outcome: Some(trogonai_proto::agent_vault::TrustedFillReplyCase::Failed(Box::new(
                    proto::TrustedFillFailed {
                        reason: failure.reason().to_proto(),
                    },
                ))),
            }
        }
    };
    if let Err(error) = nats.publish(reply_to, Bytes::from(reply.encode_to_vec())).await {
        tracing::error!(%error, "failed to publish the trusted-fill reply");
    }
}
