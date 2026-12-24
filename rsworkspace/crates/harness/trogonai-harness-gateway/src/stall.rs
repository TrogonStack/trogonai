//! Mid-stream silence detection shared by every streaming provider route.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::http::{HttpError, HttpResponse, ResponseBody};

use crate::retry::AGENT_STREAM_STALL_TIMEOUT;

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

    pub(crate) async fn head_within_budget(
        &self,
        send: impl Future<Output = Result<HttpResponse, HttpError>>,
    ) -> Result<HttpResponse, HttpError> {
        let budget = self.timer.sleep(RESPONSE_HEAD_TIMEOUT);
        futures_util::pin_mut!(send, budget);
        match futures_util::future::select(send, budget).await {
            futures_util::future::Either::Left((response, _)) => response,
            futures_util::future::Either::Right(_) => Err(HttpError::Timeout),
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
            let chunk_fut = body.next();
            let sleep_fut = self.timer.sleep(remaining);
            futures_util::pin_mut!(chunk_fut);
            futures_util::pin_mut!(sleep_fut);
            match futures_util::future::select(chunk_fut, sleep_fut).await {
                futures_util::future::Either::Left((chunk, _)) => return Ok(chunk),
                futures_util::future::Either::Right((_, _)) => {
                    if self.clock.elapsed().saturating_sub(self.last_progress) >= self.timeout {
                        return Err(HttpError::StreamStalled);
                    }
                }
            }
        }
    }
}
