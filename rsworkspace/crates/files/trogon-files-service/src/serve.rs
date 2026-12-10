//! Answers Files commands and queries over NATS request-reply.

use std::future::Future;

use async_nats::{Client, Message};
use futures::StreamExt as _;

use crate::constants::FILES_QUEUE_GROUP;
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
}

enum Endpoint {
    Decide,
    GetFileImport,
}

/// Serves both endpoints until `shutdown` resolves. Every request runs on its
/// own task; a request without a reply subject is dropped.
pub async fn serve(nats: Client, host: FilesHost, shutdown: impl Future<Output = ()>) -> Result<(), ServeError> {
    let commands = subscribe(&nats, host.command_subscription().to_owned()).await?;
    let queries = subscribe(&nats, FilesHost::query_subscription()).await?;
    let requests = futures::stream::select(
        commands.map(|message| (Endpoint::Decide, message)),
        queries.map(|message| (Endpoint::GetFileImport, message)),
    );
    requests
        .take_until(shutdown)
        .for_each(|(endpoint, message)| {
            let host = host.clone();
            let nats = nats.clone();
            async move {
                tokio::spawn(answer(nats, host, endpoint, message));
            }
        })
        .await;
    Ok(())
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
