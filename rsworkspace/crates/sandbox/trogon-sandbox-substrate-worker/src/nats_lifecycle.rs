//! Publishing lifecycle phases to a lease's evidence stream.

use async_nats::jetstream;
use async_trait::async_trait;
use trogon_sandbox_contract::LifecycleEvent;
use trogon_sandbox_protocol::LifecycleEmitter;

/// Publishes a lease's lifecycle events to its JetStream subject, waiting for the stream to store each one; an event not stored is logged.
pub struct NatsLifecycleEmitter {
    js: jetstream::Context,
    subject: String,
}

impl NatsLifecycleEmitter {
    /// An emitter that publishes through `js` on `subject`.
    pub fn new(js: jetstream::Context, subject: String) -> Self {
        Self { js, subject }
    }
}

#[async_trait]
impl LifecycleEmitter for NatsLifecycleEmitter {
    async fn emit(&self, event: LifecycleEvent) {
        trogon_sandbox_protocol::publish_lifecycle(&self.js, &self.subject, &event).await;
    }
}

#[cfg(test)]
mod tests;
