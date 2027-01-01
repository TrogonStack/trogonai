use futures::FutureExt;
use futures::future::Map;

use super::command_options::CommandOptions;
use crate::{CommandId, CommandPrincipal, Headers, ObservedExecution, StreamPosition};

// Name the closure's concrete future without allocating a boxed future.
#[doc(hidden)]
pub trait Start {
    type Future: Future;
    fn start(self, options: CommandOptions) -> Self::Future;
}

impl<F, Fut: Future> Start for F
where
    F: FnOnce(CommandOptions) -> Fut,
{
    type Future = Fut;
    fn start(self, options: CommandOptions) -> Fut {
        self(options)
    }
}

/// A single invocation. Dropping this before it is awaited performs no work.
#[must_use = "await the invocation to execute the command"]
pub struct Invocation<F> {
    pub(super) options: CommandOptions,
    pub(super) start: F,
}

impl<F: Start> Invocation<F> {
    /// Requires an empty stream, skips replay and disables conflict retries.
    pub fn expect_empty_stream(mut self) -> Self {
        self.options.expect_empty = true;
        self
    }

    /// Pins this invocation to a caller-observed revision and disables retries.
    pub fn with_expected_revision(mut self, revision: impl Into<Option<StreamPosition>>) -> Self {
        self.options.expected_revision = revision.into();
        self
    }

    /// Attaches metadata to every appended event.
    pub fn with_headers(mut self, headers: Headers) -> Self {
        self.options.headers = headers;
        self
    }

    /// Derives stable event IDs for redelivery and retries.
    pub fn with_command_id(mut self, id: impl Into<Option<CommandId>>) -> Self {
        self.options.command_id = id.into();
        self
    }

    /// Identifies the principal to authorize for this command.
    pub fn with_principal(mut self, principal: impl Into<Option<CommandPrincipal>>) -> Self {
        self.options.principal = principal.into();
        self
    }

    /// Also reports the stream position observed by the last attempt.
    pub fn observed(self) -> F::Future {
        self.start.start(self.options)
    }
}

impl<F, R> IntoFuture for Invocation<F>
where
    F: Start,
    F::Future: Future<Output = ObservedExecution<R>>,
{
    type Output = R;
    type IntoFuture = Map<F::Future, fn(ObservedExecution<R>) -> R>;

    fn into_future(self) -> Self::IntoFuture {
        self.observed().map(|observed| observed.result)
    }
}
