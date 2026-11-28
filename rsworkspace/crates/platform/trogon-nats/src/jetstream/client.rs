use async_nats::HeaderMap;
use async_nats::jetstream;
use async_nats::jetstream::AckKind;
use async_nats::jetstream::consumer::pull;
use async_nats::jetstream::message::OutboundMessage;
use async_nats::jetstream::stream;
use async_nats::subject::ToSubject;
use bytes::Bytes;

use super::message::{JsAck, JsAckWith, JsDoubleAck, JsDoubleAckWith, JsMessageRef};
use super::traits::{
    JetStreamContext, JetStreamCreateKeyValue, JetStreamDeleteStream, JetStreamGetKeyValue, JetStreamGetStream,
    JetStreamPublishMessage, JetStreamPublisher, ProvisionedStreamField, reconciled_stream_config,
};

#[derive(Clone)]
pub struct NatsJetStreamClient {
    context: jetstream::Context,
}

impl NatsJetStreamClient {
    pub fn new(context: jetstream::Context) -> Self {
        Self { context }
    }

    pub fn context(&self) -> &jetstream::Context {
        &self.context
    }
}

impl JetStreamContext for NatsJetStreamClient {
    type Error = async_nats::jetstream::context::CreateStreamError;
    type Stream = jetstream::stream::Stream;

    async fn get_or_create_stream<S: Into<stream::Config> + Send>(
        &self,
        config: S,
    ) -> Result<jetstream::stream::Stream, async_nats::jetstream::context::CreateStreamError> {
        self.context.get_or_create_stream(config).await
    }

    async fn create_or_reconcile_stream<S: Into<stream::Config> + Send>(
        &self,
        desired: S,
        owned: &[ProvisionedStreamField],
    ) -> Result<(), async_nats::jetstream::context::CreateStreamError> {
        let desired = desired.into();
        // A lookup that fails for any reason falls through to create, which
        // errors on a name already in use. Failing provisioning is the right
        // outcome for a stream we could not read: the alternative is updating
        // it from a config we never reconciled against.
        let Ok(stream) = self.context.get_stream(&desired.name).await else {
            self.context.create_stream(desired).await?;
            return Ok(());
        };
        let live = &stream.cached_info().config;
        let reconciled = reconciled_stream_config(live, &desired, owned);
        // An update would send the whole config back, so a stream already
        // holding what we declare is one we leave alone rather than one we
        // rewrite identically: no write, no window for an operator's
        // concurrent edit to fall into.
        if reconciled == *live {
            return Ok(());
        }
        self.context.update_stream(&reconciled).await?;
        Ok(())
    }

    async fn create_or_reconcile_stream_if_owned<S: Into<stream::Config> + Send>(
        &self,
        desired: S,
        owned: &[ProvisionedStreamField],
        subject_namespace: &str,
    ) -> Result<bool, async_nats::jetstream::context::CreateStreamError> {
        let desired = desired.into();
        let Ok(stream) = self.context.get_stream(&desired.name).await else {
            self.context.create_stream(desired).await?;
            return Ok(true);
        };
        let live = &stream.cached_info().config;
        if live.subjects.is_empty()
            || !live
                .subjects
                .iter()
                .all(|subject| subject.starts_with(subject_namespace))
        {
            return Ok(false);
        }
        let reconciled = reconciled_stream_config(live, &desired, owned);
        if reconciled == *live {
            return Ok(true);
        }
        self.context.update_stream(&reconciled).await?;
        Ok(true)
    }
}

pub type PublishError = async_nats::jetstream::context::PublishError;
pub type PublishAckFuture = async_nats::jetstream::context::PublishAckFuture;

impl JetStreamPublisher for NatsJetStreamClient {
    type PublishError = PublishError;
    type AckFuture = PublishAckFuture;

    async fn publish_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
    ) -> Result<Self::AckFuture, Self::PublishError> {
        self.context.publish_with_headers(subject, headers, payload).await
    }
}

impl JetStreamPublishMessage for NatsJetStreamClient {
    type PublishError = PublishError;
    type AckFuture = PublishAckFuture;

    async fn publish_message(&self, message: OutboundMessage) -> Result<Self::AckFuture, Self::PublishError> {
        self.context.publish_message(message).await
    }
}

impl JetStreamDeleteStream for NatsJetStreamClient {
    type Error = async_nats::jetstream::context::DeleteStreamError;

    async fn delete_stream(&self, name: &str) -> Result<(), Self::Error> {
        self.context.delete_stream(name).await.map(drop)
    }
}

impl JetStreamCreateKeyValue for NatsJetStreamClient {
    type Store = jetstream::kv::Store;

    async fn create_key_value(
        &self,
        config: jetstream::kv::Config,
    ) -> Result<Self::Store, async_nats::jetstream::context::CreateKeyValueError> {
        self.context.create_key_value(config).await
    }
}

impl JetStreamGetKeyValue for NatsJetStreamClient {
    type Store = jetstream::kv::Store;

    async fn get_key_value<T: Into<String> + Send>(
        &self,
        bucket: T,
    ) -> Result<Self::Store, async_nats::jetstream::context::KeyValueError> {
        self.context.get_key_value(bucket).await
    }
}

impl JsMessageRef for jetstream::Message {
    fn message(&self) -> &async_nats::Message {
        &self.message
    }
}

impl JsAck for jetstream::Message {
    type Error = async_nats::Error;

    async fn ack(&self) -> Result<(), async_nats::Error> {
        self.ack().await
    }
}

impl JsAckWith for jetstream::Message {
    type Error = async_nats::Error;

    async fn ack_with(&self, kind: AckKind) -> Result<(), async_nats::Error> {
        self.ack_with(kind).await
    }
}

impl JsDoubleAck for jetstream::Message {
    type Error = async_nats::Error;

    async fn double_ack(&self) -> Result<(), async_nats::Error> {
        self.double_ack().await
    }
}

impl JsDoubleAckWith for jetstream::Message {
    type Error = async_nats::Error;

    async fn double_ack_with(&self, kind: AckKind) -> Result<(), async_nats::Error> {
        self.double_ack_with(kind).await
    }
}

pub type NatsJetStreamConsumer = jetstream::consumer::Consumer<pull::Config>;

pub type GetStreamError = async_nats::jetstream::context::GetStreamError;
pub type ConsumerError = async_nats::jetstream::stream::ConsumerError;
pub type StreamError = async_nats::jetstream::consumer::StreamError;

impl JetStreamGetStream for NatsJetStreamClient {
    type Error = GetStreamError;
    type Stream = jetstream::stream::Stream;

    async fn get_stream<T: AsRef<str> + Send>(
        &self,
        stream_name: T,
    ) -> Result<jetstream::stream::Stream, GetStreamError> {
        self.context.get_stream(stream_name).await
    }
}
pub type MessagesError = async_nats::jetstream::consumer::pull::MessagesError;

#[cfg(test)]
mod tests;
