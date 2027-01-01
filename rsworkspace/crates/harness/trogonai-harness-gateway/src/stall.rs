//! Mid-stream silence detection shared by every streaming provider route.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::http::{HttpError, HttpResponse, ResponseBody};

use crate::retry::{AGENT_STREAM_STALL_TIMEOUT, GatewayRetryPolicy};

mod constants;
use constants::RESPONSE_HEAD_TIMEOUT;

/// How long a response body may stay silent, and the host time it is measured on.
#[derive(Clone)]
pub struct StallWindow {
    timeout: Duration,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
}

impl StallWindow {
    /// The window agent streams use, measured on the host's clock and timer.
    #[must_use]
    pub fn for_agent_stream(clock: Arc<dyn Clock>, timer: Arc<dyn Timer>) -> Self {
        Self {
            timeout: AGENT_STREAM_STALL_TIMEOUT,
            clock,
            timer,
        }
    }

    /// The agent-stream window named by `policy`.
    #[must_use]
    pub fn for_agent_stream_with_policy(
        policy: GatewayRetryPolicy,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        Self {
            timeout: policy.stream_stall_timeout(),
            clock,
            timer,
        }
    }

    pub(crate) async fn head_within_budget(
        &self,
        send: impl Future<Output = Result<HttpResponse, HttpError>>,
    ) -> Result<HttpResponse, HttpError> {
        let budget = self.timer.sleep(RESPONSE_HEAD_TIMEOUT);
        futures_util::pin_mut!(send, budget);
        match select(send, budget).await {
            Either::Left((response, _)) => response,
            Either::Right(_) => Err(HttpError::Timeout),
        }
    }

    pub(crate) fn watch(&self, cancel: CancelToken) -> StreamStallWatch {
        StreamStallWatch {
            timeout: self.timeout,
            clock: Arc::clone(&self.clock),
            timer: Arc::clone(&self.timer),
            cancel,
            last_progress: self.clock.elapsed(),
        }
    }
}

impl std::fmt::Debug for StallWindow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StallWindow")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Watches a streaming body for mid-stream silence once the head has arrived.
pub(crate) struct StreamStallWatch {
    timeout: Duration,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    pub(crate) cancel: CancelToken,
    last_progress: Duration,
}

impl StreamStallWatch {
    pub(crate) fn mark_progress(&mut self) {
        self.last_progress = self.clock.elapsed();
    }

    pub(crate) async fn next_chunk(
        &mut self,
        body: &mut ResponseBody,
    ) -> Result<Option<Result<Bytes, HttpError>>, HttpError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            let now = self.clock.elapsed();
            let elapsed = now.saturating_sub(self.last_progress);
            if elapsed >= self.timeout {
                return Err(HttpError::StreamStalled);
            }
            let remaining = self.timeout.saturating_sub(elapsed);
            let read = {
                let chunk_fut = body.next();
                let sleep_fut = self.timer.sleep(remaining);
                let cancelled = self.cancel.cancelled();
                futures_util::pin_mut!(chunk_fut, sleep_fut, cancelled);
                match select(cancelled, select(chunk_fut, sleep_fut)).await {
                    Either::Left(_) => return Err(HttpError::Cancelled),
                    Either::Right((Either::Left((chunk, _)), _)) => Some(chunk),
                    Either::Right((Either::Right(_), _)) => None,
                }
            };
            if self.cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            if let Some(chunk) = read {
                return Ok(chunk.map(|chunk| chunk.map_err(after_head)));
            }
            if self.clock.elapsed().saturating_sub(self.last_progress) >= self.timeout {
                return Err(HttpError::StreamStalled);
            }
        }
    }
}

// A body exists only once the response head arrived, so the request was served.
pub(crate) fn after_head(error: HttpError) -> HttpError {
    match error {
        HttpError::Transport { message, .. } => HttpError::Transport {
            message,
            possibly_delivered: true,
        },
        error => error,
    }
}

#[cfg(test)]
mod tests;
