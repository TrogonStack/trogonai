//! Answers Files commands and queries over NATS request-reply.

use std::future::Future;
use std::sync::Arc;

use async_nats::{Client, Message};
use futures::StreamExt as _;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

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
    commands: async_nats::Subscriber,
    queries: async_nats::Subscriber,
}

impl FilesServer {
    pub async fn bind(nats: Client, host: FilesHost) -> Result<Self, ServeError> {
        let commands = subscribe(&nats, host.command_subscription().to_owned()).await?;
        let queries = subscribe(&nats, FilesHost::query_subscription()).await?;
        nats.flush().await.map_err(ServeError::Flush)?;
        Ok(Self {
            nats,
            host,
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
            commands,
            queries,
        } = self;
        let mut requests = futures::stream::select(
            commands.map(|message| (Endpoint::Decide, message)),
            queries.map(|message| (Endpoint::GetFileImport, message)),
        );
        let limit = Arc::new(Semaphore::new(MAX_IN_FLIGHT_REQUESTS));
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
            let Some((endpoint, message)) = next else { break };
            let (nats, host) = (nats.clone(), host.clone());
            handlers.spawn(async move {
                answer(nats, host, endpoint, message).await;
                drop(permit);
            });
            while handlers.try_join_next().is_some() {}
        }
        drop(requests);
        drain(&nats, handlers).await;
    }
}

/// Binds both endpoints and serves them until `shutdown` resolves.
pub async fn serve(nats: Client, host: FilesHost, shutdown: impl Future<Output = ()>) -> Result<(), ServeError> {
    FilesServer::bind(nats, host).await?.run(shutdown).await;
    Ok(())
}

async fn drain(nats: &Client, mut handlers: JoinSet<()>) {
    let finished = tokio::time::timeout(SHUTDOWN_DRAIN, async {
        while handlers.join_next().await.is_some() {}
        nats.flush().await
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

async fn answer(nats: Client, host: FilesHost, endpoint: Endpoint, message: Message) {
    let Some(reply_to) = message.reply.clone() else {
        tracing::debug!(subject = %message.subject, "dropping a files request without a reply subject");
        return;
    };
    let reply: FilesReply = match endpoint {
        Endpoint::Decide => host.decide(message.subject.as_str(), &message.payload).await,
        Endpoint::GetFileImport => host.get_file_import(message.subject.as_str(), &message.payload).await,
    };
    let headers = reply.headers();
    if let Err(error) = nats
        .publish_with_headers(reply_to, headers, reply.into_body().into())
        .await
    {
        tracing::warn!(%error, "failed to answer a files request");
    }
}
