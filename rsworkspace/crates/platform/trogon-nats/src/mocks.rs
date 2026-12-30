use crate::client::{FlushClient, PublishClient, QueueSubscribeClient, RequestClient, SubscribeClient};
use async_nats::client::{SubscribeError, SubscribeErrorKind};
use async_nats::subject::ToSubject;
use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use futures::stream::BoxStream;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct MockError(pub String);

impl MockError {
    const CONSUMER_DELETED: &str = "consumer deleted";

    /// A consumer message-stream error that [`ConsumerLoss`] reads as a lost consumer.
    ///
    /// [`ConsumerLoss`]: crate::jetstream::ConsumerLoss
    pub fn consumer_deleted() -> Self {
        Self(Self::CONSUMER_DELETED.to_owned())
    }
}

impl crate::jetstream::ConsumerLoss for MockError {
    fn consumer_lost(&self) -> bool {
        self.0 == Self::CONSUMER_DELETED
    }
}

#[derive(Clone, Debug)]
pub struct MockNatsClient {
    published: Arc<Mutex<Vec<PublishedMessage>>>,
    subscribed_subjects: Arc<Mutex<Vec<String>>>,
    queue_subscriptions: Arc<Mutex<Vec<(String, String)>>>,
    subscribe_streams: Arc<Mutex<std::collections::VecDeque<mpsc::UnboundedReceiver<async_nats::Message>>>>,
}

#[derive(Clone, Debug)]
struct PublishedMessage {
    subject: String,
    payload: bytes::Bytes,
    headers: async_nats::HeaderMap,
}

impl MockNatsClient {
    pub fn new() -> Self {
        Self {
            published: Arc::new(Mutex::new(Vec::new())),
            subscribed_subjects: Arc::new(Mutex::new(Vec::new())),
            queue_subscriptions: Arc::new(Mutex::new(Vec::new())),
            subscribe_streams: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        }
    }

    /// Queues a stream for the next subscription, plain or queue group, in the
    /// order the subscriptions are made.
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            unbounded_channel,
            reason = "tests enqueue a finite script of messages before the mock receives a subscription"
        )
    )]
    pub fn inject_messages(&self) -> mpsc::UnboundedSender<async_nats::Message> {
        let (tx, rx) = mpsc::unbounded();
        self.subscribe_streams.lock().unwrap().push_back(rx);
        tx
    }

    pub fn published_messages(&self) -> Vec<String> {
        self.published
            .lock()
            .unwrap()
            .iter()
            .map(|m| m.subject.clone())
            .collect()
    }

    pub fn published_payloads(&self) -> Vec<bytes::Bytes> {
        self.published
            .lock()
            .unwrap()
            .iter()
            .map(|m| m.payload.clone())
            .collect()
    }

    pub fn published_headers(&self) -> Vec<async_nats::HeaderMap> {
        self.published
            .lock()
            .unwrap()
            .iter()
            .map(|m| m.headers.clone())
            .collect()
    }

    pub fn subscribed_to(&self) -> Vec<String> {
        self.subscribed_subjects.lock().unwrap().clone()
    }

    /// The `(subject, queue_group)` of every queue subscription, in order.
    pub fn queue_subscribed_to(&self) -> Vec<(String, String)> {
        self.queue_subscriptions.lock().unwrap().clone()
    }

    fn next_subscription(&self, operation: &str) -> Result<BoxStream<'static, async_nats::Message>, SubscribeError> {
        match self.subscribe_streams.lock().unwrap().pop_front() {
            Some(rx) => Ok(rx.boxed()),
            None => Err(SubscribeError::with_source(
                SubscribeErrorKind::Other,
                MockError(format!("mock: {operation} not implemented")),
            )),
        }
    }
}

impl Default for MockNatsClient {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
struct MockResponse {
    headers: async_nats::HeaderMap,
    payload: bytes::Bytes,
}

struct DelayedPublish {
    subject: String,
    entered: oneshot::Sender<()>,
}

#[derive(Clone)]
pub struct AdvancedMockNatsClient {
    base: MockNatsClient,
    requests: Arc<Mutex<Vec<PublishedMessage>>>,
    request_responses: Arc<Mutex<std::collections::HashMap<String, MockResponse>>>,
    should_fail_request: Arc<Mutex<bool>>,
    should_hang_request: Arc<Mutex<bool>>,
    should_hang_publish: Arc<Mutex<bool>>,
    publish_fail_count: Arc<Mutex<u32>>,
    publish_delay: Arc<Mutex<Option<DelayedPublish>>>,
    flush_fail_count: Arc<Mutex<u32>>,
}

impl std::fmt::Debug for AdvancedMockNatsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdvancedMockNatsClient")
            .field("base", &self.base)
            .field(
                "request_responses",
                &format!("{} configured responses", self.request_responses.lock().unwrap().len()),
            )
            .field("should_fail_request", &self.should_fail_request)
            .field("should_hang_request", &self.should_hang_request)
            .field("should_hang_publish", &self.should_hang_publish)
            .field("publish_fail_count", &self.publish_fail_count)
            .field("flush_fail_count", &self.flush_fail_count)
            .finish()
    }
}

impl AdvancedMockNatsClient {
    pub fn new() -> Self {
        Self {
            base: MockNatsClient::new(),
            requests: Arc::new(Mutex::new(Vec::new())),
            request_responses: Arc::new(Mutex::new(std::collections::HashMap::new())),
            should_fail_request: Arc::new(Mutex::new(false)),
            should_hang_request: Arc::new(Mutex::new(false)),
            should_hang_publish: Arc::new(Mutex::new(false)),
            publish_fail_count: Arc::new(Mutex::new(0)),
            publish_delay: Arc::new(Mutex::new(None)),
            flush_fail_count: Arc::new(Mutex::new(0)),
        }
    }

    pub fn fail_next_flush(&self) {
        *self.flush_fail_count.lock().unwrap() = 1;
    }

    pub fn fail_next_publish(&self) {
        *self.publish_fail_count.lock().unwrap() = 1;
    }

    /// Fail the next `n` publish attempts. Use 4 to exhaust standard retry (1 + 3 retries).
    pub fn fail_publish_count(&self, n: u32) {
        *self.publish_fail_count.lock().unwrap() = n;
    }

    /// Keeps one chosen publish pending while a test observes unfinished background work.
    pub fn delay_next_publish_to(&self, subject: &str) -> oneshot::Receiver<()> {
        let (entered, receiver) = oneshot::channel();
        *self.publish_delay.lock().unwrap() = Some(DelayedPublish {
            subject: subject.to_owned(),
            entered,
        });
        receiver
    }

    pub fn set_response(&self, subject: &str, response: bytes::Bytes) {
        self.set_response_wire(subject, async_nats::HeaderMap::new(), response);
    }

    pub fn set_response_wire(&self, subject: &str, headers: async_nats::HeaderMap, response: bytes::Bytes) {
        self.request_responses.lock().unwrap().insert(
            subject.to_string(),
            MockResponse {
                headers,
                payload: response,
            },
        );
    }

    pub fn fail_next_request(&self) {
        *self.should_fail_request.lock().unwrap() = true;
    }

    pub fn hang_next_request(&self) {
        *self.should_hang_request.lock().unwrap() = true;
    }

    pub fn hang_next_publish(&self) {
        *self.should_hang_publish.lock().unwrap() = true;
    }

    pub fn published_messages(&self) -> Vec<String> {
        self.base.published_messages()
    }

    pub fn published_payloads(&self) -> Vec<bytes::Bytes> {
        self.base.published_payloads()
    }

    pub fn published_headers(&self) -> Vec<async_nats::HeaderMap> {
        self.base.published_headers()
    }

    pub fn requested_headers(&self) -> Vec<async_nats::HeaderMap> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|message| message.headers.clone())
            .collect()
    }

    pub fn requested_payloads(&self) -> Vec<bytes::Bytes> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|message| message.payload.clone())
            .collect()
    }

    pub fn subscribed_to(&self) -> Vec<String> {
        self.base.subscribed_to()
    }

    pub fn queue_subscribed_to(&self) -> Vec<(String, String)> {
        self.base.queue_subscribed_to()
    }

    pub fn clear_responses(&self) {
        self.request_responses.lock().unwrap().clear();
    }

    pub fn inject_messages(&self) -> futures::channel::mpsc::UnboundedSender<async_nats::Message> {
        self.base.inject_messages()
    }
}

impl Default for AdvancedMockNatsClient {
    fn default() -> Self {
        Self::new()
    }
}

impl SubscribeClient for MockNatsClient {
    type SubscribeError = SubscribeError;
    type Subscription = BoxStream<'static, async_nats::Message>;

    async fn subscribe<S: ToSubject + Send>(&self, subject: S) -> Result<Self::Subscription, SubscribeError> {
        self.subscribed_subjects
            .lock()
            .unwrap()
            .push(subject.to_subject().to_string());

        self.next_subscription("subscribe")
    }
}

impl QueueSubscribeClient for MockNatsClient {
    type QueueSubscribeError = SubscribeError;
    type QueueSubscription = BoxStream<'static, async_nats::Message>;

    async fn queue_subscribe<S: ToSubject + Send>(
        &self,
        subject: S,
        queue_group: String,
    ) -> Result<Self::QueueSubscription, SubscribeError> {
        self.queue_subscriptions
            .lock()
            .unwrap()
            .push((subject.to_subject().to_string(), queue_group));

        self.next_subscription("queue subscribe")
    }
}

impl RequestClient for MockNatsClient {
    type RequestError = MockError;

    async fn request_with_headers<S: ToSubject + Send>(
        &self,
        _subject: S,
        _headers: async_nats::HeaderMap,
        _payload: bytes::Bytes,
    ) -> Result<async_nats::Message, MockError> {
        Err(MockError("mock: request not implemented".to_string()))
    }

    async fn request_with_headers_and_timeout<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: async_nats::HeaderMap,
        payload: bytes::Bytes,
        _timeout: std::time::Duration,
    ) -> Result<async_nats::Message, MockError> {
        RequestClient::request_with_headers(self, subject, headers, payload).await
    }
}

impl PublishClient for MockNatsClient {
    type PublishError = MockError;

    async fn publish_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        _headers: async_nats::HeaderMap,
        payload: bytes::Bytes,
    ) -> Result<(), MockError> {
        self.published.lock().unwrap().push(PublishedMessage {
            subject: subject.to_subject().to_string(),
            payload,
            headers: _headers,
        });
        Ok(())
    }
}

impl FlushClient for MockNatsClient {
    type FlushError = MockError;

    async fn flush(&self) -> Result<(), MockError> {
        Ok(())
    }
}

impl SubscribeClient for AdvancedMockNatsClient {
    type SubscribeError = SubscribeError;
    type Subscription = BoxStream<'static, async_nats::Message>;

    async fn subscribe<S: ToSubject + Send>(&self, subject: S) -> Result<Self::Subscription, SubscribeError> {
        self.base.subscribe(subject).await
    }
}

impl QueueSubscribeClient for AdvancedMockNatsClient {
    type QueueSubscribeError = SubscribeError;
    type QueueSubscription = BoxStream<'static, async_nats::Message>;

    async fn queue_subscribe<S: ToSubject + Send>(
        &self,
        subject: S,
        queue_group: String,
    ) -> Result<Self::QueueSubscription, SubscribeError> {
        self.base.queue_subscribe(subject, queue_group).await
    }
}

impl RequestClient for AdvancedMockNatsClient {
    type RequestError = MockError;

    async fn request_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: async_nats::HeaderMap,
        payload: bytes::Bytes,
    ) -> Result<async_nats::Message, MockError> {
        let subject = subject.to_subject().to_string();
        self.requests.lock().unwrap().push(PublishedMessage {
            subject: subject.clone(),
            payload,
            headers,
        });
        let should_hang = *self.should_hang_request.lock().unwrap();
        if should_hang {
            *self.should_hang_request.lock().unwrap() = false;
            std::future::pending::<()>().await;
        }
        let should_fail = *self.should_fail_request.lock().unwrap();
        if should_fail {
            *self.should_fail_request.lock().unwrap() = false;
            return Err(MockError("simulated request failure".to_string()));
        }

        if let Some(response) = self.request_responses.lock().unwrap().get(&subject) {
            Ok(async_nats::Message {
                subject: subject.clone().into(),
                reply: None,
                payload: response.payload.clone(),
                headers: Some(response.headers.clone()),
                length: response.payload.len(),
                status: None,
                description: None,
            })
        } else {
            Err(MockError(format!("no response configured for subject: {}", subject)))
        }
    }

    async fn request_with_headers_and_timeout<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: async_nats::HeaderMap,
        payload: bytes::Bytes,
        _timeout: std::time::Duration,
    ) -> Result<async_nats::Message, MockError> {
        RequestClient::request_with_headers(self, subject, headers, payload).await
    }
}

impl PublishClient for AdvancedMockNatsClient {
    type PublishError = MockError;

    async fn publish_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: async_nats::HeaderMap,
        payload: bytes::Bytes,
    ) -> Result<(), MockError> {
        let delayed = {
            let mut pending = self.publish_delay.lock().unwrap();
            if pending
                .as_ref()
                .is_some_and(|delay| delay.subject.as_str() == subject.to_subject().as_str())
            {
                pending.take()
            } else {
                None
            }
        };
        if let Some(delay) = delayed {
            let _ = delay.entered.send(());
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        let should_hang = {
            let mut should_hang = self.should_hang_publish.lock().unwrap();
            if *should_hang {
                *should_hang = false;
                true
            } else {
                false
            }
        };
        if should_hang {
            std::future::pending::<()>().await;
        }
        let should_fail = {
            let mut count = self.publish_fail_count.lock().unwrap();
            if *count > 0 {
                *count -= 1;
                true
            } else {
                false
            }
        };
        if should_fail {
            return Err(MockError("simulated publish failure".to_string()));
        }
        self.base.publish_with_headers(subject, headers, payload).await
    }
}

impl FlushClient for AdvancedMockNatsClient {
    type FlushError = MockError;

    async fn flush(&self) -> Result<(), MockError> {
        let should_fail = {
            let mut count = self.flush_fail_count.lock().unwrap();
            if *count > 0 {
                *count -= 1;
                true
            } else {
                false
            }
        };
        if should_fail {
            return Err(MockError("simulated flush failure".to_string()));
        }
        self.base.flush().await
    }
}

#[cfg(test)]
mod tests;
