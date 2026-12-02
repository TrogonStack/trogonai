use async_nats::subject::ToSubject;
use async_nats::{Client as NatsAsyncClient, HeaderMap, Message};
use bytes::Bytes;
use futures::Stream;
use std::error::Error;
use std::future::Future;
use std::time::Duration;

pub trait SubscribeClient: Send + Sync + Clone + 'static {
    type SubscribeError: Error + Send + Sync;
    type Subscription: Stream<Item = Message> + Unpin + Send + 'static;

    fn subscribe<S: ToSubject + Send>(
        &self,
        subject: S,
    ) -> impl Future<Output = Result<Self::Subscription, Self::SubscribeError>> + Send;
}

/// Subscribes as one member of a queue group, so each message on the subject
/// reaches one member of the group rather than every subscriber.
///
/// The associated types are named apart from [`SubscribeClient`]'s so a client
/// bound by both traits keeps each one unambiguous.
pub trait QueueSubscribeClient: Send + Sync + Clone + 'static {
    type QueueSubscribeError: Error + Send + Sync;
    type QueueSubscription: Stream<Item = Message> + Unpin + Send + 'static;

    fn queue_subscribe<S: ToSubject + Send>(
        &self,
        subject: S,
        queue_group: String,
    ) -> impl Future<Output = Result<Self::QueueSubscription, Self::QueueSubscribeError>> + Send;
}

pub trait RequestClient: Send + Sync + Clone + 'static {
    type RequestError: Error + Send + Sync;

    fn request_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
    ) -> impl Future<Output = Result<Message, Self::RequestError>> + Send;

    /// Sends a request like [`Self::request_with_headers`], and waits up to
    /// `timeout` for the reply instead of the client's own default.
    ///
    /// An `async_nats` client gives up on every request after the
    /// `request_timeout` it was connected with (10 s unless set), however long
    /// the caller means to wait, so a caller with a deadline of its own passes
    /// it here. It has no default, so a wrapper around another client has to
    /// decide to forward it rather than fall back to the capped request.
    fn request_with_headers_and_timeout<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
        timeout: Duration,
    ) -> impl Future<Output = Result<Message, Self::RequestError>> + Send;
}

pub trait PublishClient: Send + Sync + Clone + 'static {
    type PublishError: Error + Send + Sync;

    fn publish_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
    ) -> impl Future<Output = Result<(), Self::PublishError>> + Send;
}

pub trait FlushClient: Send + Sync + Clone + 'static {
    type FlushError: Error + Send + Sync;

    fn flush(&self) -> impl Future<Output = Result<(), Self::FlushError>> + Send;
}

impl SubscribeClient for NatsAsyncClient {
    type SubscribeError = async_nats::client::SubscribeError;
    type Subscription = async_nats::Subscriber;

    async fn subscribe<S: ToSubject + Send>(&self, subject: S) -> Result<Self::Subscription, Self::SubscribeError> {
        self.subscribe(subject).await
    }
}

impl QueueSubscribeClient for NatsAsyncClient {
    type QueueSubscribeError = async_nats::client::SubscribeError;
    type QueueSubscription = async_nats::Subscriber;

    async fn queue_subscribe<S: ToSubject + Send>(
        &self,
        subject: S,
        queue_group: String,
    ) -> Result<Self::QueueSubscription, Self::QueueSubscribeError> {
        self.queue_subscribe(subject, queue_group).await
    }
}

impl RequestClient for NatsAsyncClient {
    type RequestError = async_nats::client::RequestError;

    async fn request_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
    ) -> Result<Message, Self::RequestError> {
        self.request_with_headers(subject, headers, payload).await
    }

    async fn request_with_headers_and_timeout<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
        timeout: Duration,
    ) -> Result<Message, Self::RequestError> {
        let request = async_nats::Request::new()
            .headers(headers)
            .payload(payload)
            .timeout(Some(timeout));
        self.send_request(subject, request).await
    }
}

impl PublishClient for NatsAsyncClient {
    type PublishError = async_nats::client::PublishError;

    async fn publish_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
    ) -> Result<(), Self::PublishError> {
        self.publish_with_headers(subject, headers, payload).await
    }
}

impl FlushClient for NatsAsyncClient {
    type FlushError = async_nats::client::FlushError;

    async fn flush(&self) -> Result<(), Self::FlushError> {
        self.flush().await
    }
}

#[cfg(test)]
mod tests;
