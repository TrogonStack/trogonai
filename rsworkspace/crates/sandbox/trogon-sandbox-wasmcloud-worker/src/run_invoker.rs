use std::time::Duration;

use async_trait::async_trait;

use crate::{InvokeError, Invoker, RunOutcome};

/// Runs a published guest once through the host's ingress.
#[async_trait]
pub trait RunInvoker: Send + Sync {
    async fn run(
        &self,
        ingress_url: &str,
        host: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<RunOutcome, InvokeError>;
}

#[async_trait]
impl RunInvoker for Invoker {
    async fn run(
        &self,
        ingress_url: &str,
        host: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<RunOutcome, InvokeError> {
        Invoker::run(self, ingress_url, host, token, deadline).await
    }
}
