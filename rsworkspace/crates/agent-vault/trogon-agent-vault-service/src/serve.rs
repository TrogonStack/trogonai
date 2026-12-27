//! Answers Agent Vault commands and queries over NATS request-reply.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::{Client, Message};
use futures::{Stream, StreamExt as _};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use trogon_decider_nats_server::QueryDispatcher;

use crate::constants::{MAX_IN_FLIGHT_REQUESTS, QUEUE_GROUP, SHUTDOWN_DRAIN};
use crate::host::Endpoints;

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("failed to subscribe to '{subject}': {source}")]
    Subscribe {
        subject: String,
        #[source]
        source: async_nats::SubscribeError,
    },
    #[error("failed to confirm the agent vault subscriptions with the server: {0}")]
    Flush(#[source] async_nats::client::FlushError),
}

#[derive(Clone, Copy)]
enum Endpoint {
    Execute,
    Query,
}

/// Both endpoints, subscribed and confirmed by the server, so a request sent
/// after [`AgentVaultServer::bind`] returns reaches this process.
pub struct AgentVaultServer {
    nats: Client,
    endpoints: Endpoints,
    execute: async_nats::Subscriber,
    query: async_nats::Subscriber,
}

impl AgentVaultServer {
    pub async fn bind(nats: Client, endpoints: Endpoints) -> Result<Self, ServeError> {
        let execute = subscribe(&nats, endpoints.execute_subscription().to_owned()).await?;
        let query = subscribe(&nats, endpoints.query_subscription().to_owned()).await?;
        nats.flush().await.map_err(ServeError::Flush)?;
        Ok(Self {
            nats,
            endpoints,
            execute,
            query,
        })
    }

    /// Serves until `shutdown` resolves, with at most
    /// [`MAX_IN_FLIGHT_REQUESTS`] requests running at once. On shutdown intake
    /// stops first, then admitted requests get [`SHUTDOWN_DRAIN`] to answer. A
    /// request without a reply subject is dropped.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        let Self {
            nats,
            endpoints,
            execute,
            query,
        } = self;
        let requests = futures::stream::select(
            execute.map(|message| (Endpoint::Execute, message)),
            query.map(|message| (Endpoint::Query, message)),
        );
        let handlers = admit(requests, MAX_IN_FLIGHT_REQUESTS, shutdown, |(endpoint, message)| {
            let dispatcher = match endpoint {
                Endpoint::Execute => endpoints.execute.clone(),
                Endpoint::Query => endpoints.query.clone(),
            };
            answer(nats.clone(), dispatcher, message)
        })
        .await;
        drain(SHUTDOWN_DRAIN, handlers, nats.flush()).await;
    }
}

pub async fn serve(nats: Client, endpoints: Endpoints, shutdown: impl Future<Output = ()>) -> Result<(), ServeError> {
    AgentVaultServer::bind(nats, endpoints).await?.run(shutdown).await;
    Ok(())
}

async fn admit<T, Fut>(
    mut requests: impl Stream<Item = T> + Unpin,
    limit: usize,
    shutdown: impl Future<Output = ()>,
    handle: impl Fn(T) -> Fut,
) -> JoinSet<()>
where
    Fut: Future<Output = ()> + Send + 'static,
{
    let limit = Arc::new(Semaphore::new(limit));
    let mut handlers = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        let permit = tokio::select! {
            biased;
            () = &mut shutdown => break,
            permit = Arc::clone(&limit).acquire_owned() => permit,
        };
        let Ok(permit) = permit else { break };
        let next = tokio::select! {
            biased;
            () = &mut shutdown => break,
            next = requests.next() => next,
        };
        let Some(request) = next else { break };
        let handler = handle(request);
        handlers.spawn(async move {
            handler.await;
            drop(permit);
        });
        while handlers.try_join_next().is_some() {}
    }
    handlers
}

async fn drain<E: std::fmt::Display>(
    period: Duration,
    mut handlers: JoinSet<()>,
    flush: impl Future<Output = Result<(), E>>,
) {
    let finished = tokio::time::timeout(period, async {
        while handlers.join_next().await.is_some() {}
        flush.await
    })
    .await;
    match finished {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "failed to flush agent vault replies on shutdown"),
        Err(_) => {
            tracing::warn!(
                pending = handlers.len(),
                "agent vault requests still running after the shutdown drain; abandoning them"
            );
            handlers.abort_all();
        }
    }
}

async fn subscribe(nats: &Client, subject: String) -> Result<async_nats::Subscriber, ServeError> {
    nats.queue_subscribe(subject.clone(), QUEUE_GROUP.to_owned())
        .await
        .map_err(|source| ServeError::Subscribe { subject, source })
}

async fn answer(nats: Client, dispatcher: QueryDispatcher, message: Message) {
    let Some(reply_to) = message.reply.clone() else {
        tracing::debug!(subject = %message.subject, "dropping an agent vault request without a reply subject");
        return;
    };
    let reply = dispatcher
        .dispatch(message.subject.as_str(), &message.payload, message.headers.as_ref())
        .await;
    let headers = reply.headers();
    if let Err(error) = nats
        .publish_with_headers(reply_to, headers, reply.into_body().into())
        .await
    {
        tracing::warn!(%error, "failed to answer an agent vault request");
    }
}
