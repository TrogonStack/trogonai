//! Answers membership commands over NATS request-reply, and keeps the
//! membership bucket caught up between commands.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::{Client, Message};
use futures::{Stream, StreamExt as _};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use trogon_decider_nats_server::QueryDispatcher;

use crate::constants::{MAX_IN_FLIGHT_REQUESTS, PROJECTOR_TICK, QUEUE_GROUP, SHUTDOWN_DRAIN};
use crate::projector::MembershipProjector;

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

/// The endpoint, subscribed and confirmed by the server, so a request sent
/// after [`MembershipServer::bind`] returns reaches this process.
pub struct MembershipServer {
    nats: Client,
    dispatcher: QueryDispatcher,
    execute: async_nats::Subscriber,
}

impl MembershipServer {
    pub async fn bind(nats: Client, dispatcher: QueryDispatcher) -> Result<Self, ServeError> {
        let subject = dispatcher.endpoint().subscription().to_owned();
        let execute = nats
            .queue_subscribe(subject.clone(), QUEUE_GROUP.to_owned())
            .await
            .map_err(|source| ServeError::Subscribe { subject, source })?;
        nats.flush().await.map_err(ServeError::Flush)?;
        Ok(Self {
            nats,
            dispatcher,
            execute,
        })
    }

    /// Serves until `shutdown` resolves, with at most
    /// [`MAX_IN_FLIGHT_REQUESTS`] requests running at once, then gives admitted
    /// requests [`SHUTDOWN_DRAIN`] to answer.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        let Self {
            nats,
            dispatcher,
            execute,
        } = self;
        let handlers = admit(execute, MAX_IN_FLIGHT_REQUESTS, shutdown, |message| {
            answer(nats.clone(), dispatcher.clone(), message)
        })
        .await;
        drain(SHUTDOWN_DRAIN, handlers, nats.flush()).await;
    }
}

/// Catches the bucket up every [`PROJECTOR_TICK`] until `shutdown` resolves.
pub async fn keep_projecting(projector: Arc<MembershipProjector>, shutdown: impl Future<Output = ()>) {
    tokio::pin!(shutdown);
    let mut tick = tokio::time::interval(PROJECTOR_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => break,
            _ = tick.tick() => {
                if let Err(error) = projector.catch_up().await {
                    tracing::warn!(%error, "the membership projector failed; retrying on the next tick");
                }
            }
        }
    }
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
        Ok(Err(error)) => tracing::warn!(%error, "failed to flush membership replies on shutdown"),
        Err(_) => {
            tracing::warn!(
                pending = handlers.len(),
                "membership requests still running after the shutdown drain; abandoning them"
            );
            handlers.abort_all();
        }
    }
}

async fn answer(nats: Client, dispatcher: QueryDispatcher, message: Message) {
    let Some(reply_to) = message.reply.clone() else {
        tracing::debug!(subject = %message.subject, "dropping a membership request without a reply subject");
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
        tracing::warn!(%error, "failed to answer a membership request");
    }
}
