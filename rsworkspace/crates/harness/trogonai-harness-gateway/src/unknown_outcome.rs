//! What becomes of a request a configured provider may already have served.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures_util::Stream;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, StreamEvent};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FinishReason, HttpStatus};

/// Whether a request that may already have been served is sent again.
///
/// A provider reached directly is retried, because a lost turn costs a person
/// more than a repeated request. A provider that meters every request, such as
/// a model gateway enforcing a budget, has to be the only one deciding that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnknownOutcome {
    /// Leave the turn loop's own recovery in charge.
    #[default]
    Retry,
    /// Report [`ProviderError::OutcomeUnknown`], which nothing sends again.
    Stop,
}

impl UnknownOutcome {
    /// Applies the policy to a request that failed before any event arrived.
    pub(crate) fn settle(self, error: ProviderError) -> ProviderError {
        match self {
            Self::Retry => error,
            Self::Stop => unless_refused(error, false),
        }
    }

    /// Applies the policy to a request answered with `status` instead of a stream.
    pub(crate) fn settle_refusal(self, error: ProviderError, status: Option<HttpStatus>) -> ProviderError {
        match (self, error) {
            (Self::Stop, ProviderError::Upstream { message, .. }) if status.is_some_and(refuses_the_request) => {
                ProviderError::BadRequest(message)
            }
            (_, error) => self.settle(error),
        }
    }

    /// Applies the policy to every event of an open stream.
    pub(crate) fn guard(self, events: EventStream) -> EventStream {
        match self {
            Self::Retry => events,
            Self::Stop => Box::pin(GuardedStream {
                events,
                progress: Progress::Opened,
            }),
        }
    }
}

/// Names the outcome unknown unless the failure proves the request went unserved.
///
/// A rate limit is a refusal only until the answer starts: after that the
/// provider has already done some of the work.
fn unless_refused(error: ProviderError, answered: bool) -> ProviderError {
    match error {
        ProviderError::Transport { message, failure } if !failure.is_retry_safe() => {
            ProviderError::OutcomeUnknown(message)
        }
        ProviderError::Upstream { message, .. } => ProviderError::OutcomeUnknown(message),
        ProviderError::RateLimited { .. } if answered => ProviderError::OutcomeUnknown(error.to_string()),
        error => error,
    }
}

/// Whether `status` says the provider turned the request away unserved.
///
/// The two it leaves out say someone stopped waiting, not that nothing ran.
fn refuses_the_request(status: HttpStatus) -> bool {
    matches!(status.code(), 400..=407 | 409..=498)
}

/// Whether the provider ended a turn without saying how it went.
fn ended_unsettled(completion: &ProviderCompletion) -> bool {
    matches!(completion.finish_reason, None | Some(FinishReason::ProviderError))
}

fn unfinished() -> ProviderError {
    ProviderError::OutcomeUnknown("the answer ended before the provider finished it".to_owned())
}

/// Where a guarded stream has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    Opened,
    Answered,
    Settled,
}

struct GuardedStream {
    events: EventStream,
    progress: Progress,
}

impl Stream for GuardedStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let next = match std::task::ready!(this.events.as_mut().poll_next(cx)) {
            Some(Ok(StreamEvent::Finished(completion))) if ended_unsettled(&completion) => Err(unfinished()),
            Some(Ok(event @ StreamEvent::Finished(_))) => Ok(event),
            Some(Ok(event)) => {
                if !matches!(&event, StreamEvent::Content(text) if text.is_empty()) {
                    this.progress = Progress::Answered;
                }
                return Poll::Ready(Some(Ok(event)));
            }
            Some(Err(error)) => Err(unless_refused(error, this.progress == Progress::Answered)),
            None if this.progress == Progress::Settled => return Poll::Ready(None),
            None => Err(unfinished()),
        };
        this.progress = Progress::Settled;
        Poll::Ready(Some(next))
    }
}

#[cfg(test)]
mod tests;
