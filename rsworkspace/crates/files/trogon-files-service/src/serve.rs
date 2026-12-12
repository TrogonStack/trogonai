//! Answers Files commands and queries over NATS request-reply.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::{Client, HeaderMap, Message};
use futures::{Stream, StreamExt as _};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use trogon_decider_nats_server::{QueryDispatcher, QueryReply};

use crate::constants::{FILES_QUEUE_GROUP, MAX_IN_FLIGHT_REQUESTS, SHUTDOWN_DRAIN};
use crate::host::FilesHost;
use crate::reply::FilesReply;

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("failed to subscribe to '{subject}': {source}")]
    Subscribe {
        subject: String,
        #[source]
        source: async_nats::SubscribeError,
    },
    #[error("failed to confirm the files subscriptions with the server: {0}")]
    Flush(#[source] async_nats::client::FlushError),
}

enum Endpoint {
    Decide,
    GetFileImport,
}

/// Both endpoints, subscribed and confirmed by the server, so a request sent
/// after [`FilesServer::bind`] returns reaches this host.
pub struct FilesServer {
    nats: Client,
    host: FilesHost,
    query: QueryDispatcher,
    commands: async_nats::Subscriber,
    queries: async_nats::Subscriber,
}

impl FilesServer {
    pub async fn bind(nats: Client, host: FilesHost) -> Result<Self, ServeError> {
        let query = host.query_dispatcher();
        let commands = subscribe(&nats, host.command_subscription().to_owned()).await?;
        let queries = subscribe(&nats, query.endpoint().subscription().to_owned()).await?;
        nats.flush().await.map_err(ServeError::Flush)?;
        Ok(Self {
            nats,
            host,
            query,
            commands,
            queries,
        })
    }

    /// Serves until `shutdown` resolves. At most [`MAX_IN_FLIGHT_REQUESTS`]
    /// requests run at once; past that, requests wait in the subscription
    /// rather than as tasks. On shutdown intake stops first, then the admitted
    /// requests get up to [`SHUTDOWN_DRAIN`] to answer, so a command that
    /// committed still reaches its caller. A request without a reply subject
    /// is dropped.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        let Self {
            nats,
            host,
            query,
            commands,
            queries,
        } = self;
        let requests = futures::stream::select(
            commands.map(|message| (Endpoint::Decide, message)),
            queries.map(|message| (Endpoint::GetFileImport, message)),
        );
        let handlers = admit(requests, MAX_IN_FLIGHT_REQUESTS, shutdown, |(endpoint, message)| {
            answer(nats.clone(), host.clone(), query.clone(), endpoint, message)
        })
        .await;
        drain(SHUTDOWN_DRAIN, handlers, nats.flush()).await;
    }
}

enum Reply {
    Command(FilesReply),
    Query(QueryReply),
}

impl Reply {
    fn headers(&self) -> HeaderMap {
        match self {
            Self::Command(reply) => reply.headers(),
            Self::Query(reply) => reply.headers(),
        }
    }

    fn into_body(self) -> Vec<u8> {
        match self {
            Self::Command(reply) => reply.into_body(),
            Self::Query(reply) => reply.into_body(),
        }
    }
}

/// Spawns `handle` for every request until `requests` ends or `shutdown`
/// resolves, with at most `limit` handlers running at once. Requests past
/// that wait in `requests`, which is dropped before this returns so intake
/// stops ahead of the drain.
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

/// Binds both endpoints and serves them until `shutdown` resolves.
pub async fn serve(nats: Client, host: FilesHost, shutdown: impl Future<Output = ()>) -> Result<(), ServeError> {
    FilesServer::bind(nats, host).await?.run(shutdown).await;
    Ok(())
}

/// Waits up to `period` for the admitted handlers and then `flush`, and
/// abandons the handlers still running after it.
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
        Ok(Err(error)) => tracing::warn!(%error, "failed to flush files replies on shutdown"),
        Err(_) => {
            tracing::warn!(
                pending = handlers.len(),
                "files requests still running after the shutdown drain; abandoning them"
            );
            handlers.abort_all();
        }
    }
}

async fn subscribe(nats: &Client, subject: String) -> Result<async_nats::Subscriber, ServeError> {
    nats.queue_subscribe(subject.clone(), FILES_QUEUE_GROUP.to_owned())
        .await
        .map_err(|source| ServeError::Subscribe { subject, source })
}

async fn answer(nats: Client, host: FilesHost, query: QueryDispatcher, endpoint: Endpoint, message: Message) {
    let Some(reply_to) = message.reply.clone() else {
        tracing::debug!(subject = %message.subject, "dropping a files request without a reply subject");
        return;
    };
    let reply = match endpoint {
        Endpoint::Decide => Reply::Command(host.decide(message.subject.as_str(), &message.payload).await),
        Endpoint::GetFileImport => Reply::Query(
            query
                .dispatch(message.subject.as_str(), &message.payload, message.headers.as_ref())
                .await,
        ),
    };
    let headers = reply.headers();
    if let Err(error) = nats
        .publish_with_headers(reply_to, headers, reply.into_body().into())
        .await
    {
        tracing::warn!(%error, "failed to answer a files request");
    }
}

#[cfg(test)]
mod tests;
