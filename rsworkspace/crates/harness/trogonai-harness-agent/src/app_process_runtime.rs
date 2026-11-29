//! Driving one queued prompt from the application surface.

use async_trait::async_trait;
use trogonai_harness_contracts::failure::{
    Detail, ExecutionFailure, execution_error_message, execution_error_suggestion,
};
use trogonai_harness_output::compaction_activity::{CompactionError, ErrorProvenance, OperationId};
use trogonai_harness_types::{NoticeTone, SemanticNotice, ToolName, TurnId};

use crate::parallel_execution::ToolRunError;
use crate::prompt_queue::QueuedPrompt;
use crate::worker_event::WorkerEvent;
use crate::worker_runtime::WorkerRuntime;

/// The worker-surface behavior required before a queued prompt may run.
pub trait WorkerSurfaceTick {
    /// An error that stops admission before the prompt itself runs.
    type Error;

    /// Admits pending UI events and refreshes visible background state.
    ///
    /// # Errors
    ///
    /// Returns the surface failure that prevents this prompt from starting.
    fn tick_worker_surface(&mut self) -> Result<(), Self::Error>;
}

/// One item the cooperative process driver may run.
#[derive(Debug, Clone, Copy)]
pub enum CooperativeWork<'prompt> {
    /// A queued prompt.
    Prompt(&'prompt QueuedPrompt),
    /// Context compaction waiting behind the queue.
    CompactContext {
        /// The turn it belongs to.
        turn_id: TurnId,
        /// Which compaction operation it is.
        operation_id: Option<OperationId>,
    },
}

/// Whether a compaction failure was already routed to the activity row.
#[must_use]
pub fn compaction_error_handled(
    work: CooperativeWork<'_>,
    provenance: Option<&ErrorProvenance>,
    err: CompactionError,
) -> bool {
    let Some(failure) = provenance else {
        return false;
    };
    if failure.err != err {
        return false;
    }
    match work {
        CooperativeWork::Prompt(prompt) => failure.turn_id == Some(prompt.turn_id.get()),
        CooperativeWork::CompactContext { turn_id, operation_id } => {
            failure.turn_id == Some(turn_id.get()) && operation_id == Some(failure.operation_id)
        }
    }
}

/// What the process driver needs from its application.
#[async_trait(?Send)]
pub trait CooperativePromptApp: WorkerSurfaceTick {
    /// The queue from which work is admitted.
    fn worker_runtime(&mut self) -> &mut WorkerRuntime;

    /// Makes the admitted prompt visible before model work can suspend.
    ///
    /// # Errors
    ///
    /// Returns a surface failure that prevents this prompt from starting.
    fn flush_frame(&mut self) -> Result<(), Self::Error>;

    /// Runs one prompt that has already been admitted.
    ///
    /// # Errors
    ///
    /// Returns the prompt failure to report to the surface.
    async fn process_queued_prompt(&mut self, prompt: QueuedPrompt) -> Result<(), PromptFailure>;
}

/// A prompt failure's meaning at the application boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptFailureKind {
    /// Route recovery deliberately stopped this attempt and already presented it.
    RouteRecoveryStopped,
    /// Establishing the provider connection exceeded its fixed deadline.
    ConnectionSetupTimedOut,
    /// TLS could not be initialized while establishing the connection.
    TlsInitializationFailed,
    /// The provider stream ended before a complete response arrived.
    StreamInterrupted,
    /// Parsing reached the end of incomplete input.
    UnexpectedEndOfInput,
    /// Input was not valid JSON.
    SyntaxError,
    /// A required input field was absent.
    MissingField,
    /// An enum carried an unsupported value.
    InvalidEnumTag,
    /// Input carried a field the schema does not accept.
    UnknownField,
    /// An image exceeded the request limit.
    ImageTooLarge,
    /// An MCP elicitation form timed out while waiting for input.
    McpInputTimedOut,
    /// A failure with no application-specific explanation.
    Other,
}

/// An owned failure crossing from prompt execution into the process driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptFailure {
    name: String,
    kind: PromptFailureKind,
}

impl PromptFailure {
    /// A failure reported under `name` and classified for presentation.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: PromptFailureKind) -> Self {
        Self {
            name: name.into(),
            kind,
        }
    }

    /// A failure for which the application has no more specific presentation.
    #[must_use]
    pub fn other(name: impl Into<String>) -> Self {
        Self::new(name, PromptFailureKind::Other)
    }

    /// The stable failure name exposed to callers.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How the application presents this failure.
    #[must_use]
    pub const fn kind(&self) -> PromptFailureKind {
        self.kind
    }
}

/// Runs the next admitted prompt, if there is one.
///
/// A prompt failure becomes one worker event unless route recovery already presented it. Either
/// way the worker is marked finished.
///
/// # Errors
///
/// Returns an application surface error from the tick or frame flush. Prompt
/// execution failures are reported through the worker event stream.
pub async fn process_next_cooperative_prompt<A>(
    app: &mut A,
    tracer: &trogonai_harness_host::trace::Tracer,
) -> Result<(), A::Error>
where
    A: CooperativePromptApp,
{
    let Some(prompt) = app.worker_runtime().try_take_next_prompt(tracer) else {
        return Ok(());
    };

    app.tick_worker_surface()?;
    app.flush_frame()?;

    if let Err(failure) = app.process_queued_prompt(prompt).await
        && failure.kind() != PromptFailureKind::RouteRecoveryStopped
    {
        app.worker_runtime()
            .push_event(WorkerEvent::ErrorText(Box::new(SemanticNotice::new(
                "system",
                NoticeTone::Error,
                format_error_body("request failed", &failure),
            ))));
    }
    app.worker_runtime().finish_processing(tracer);
    Ok(())
}

/// What the model is told about a tool call that could not run.
///
/// The shared execution-failure shape lives below both application and worker
/// runtimes, so this declaration delegates rather than recreating it.
#[must_use]
pub fn format_tool_execution_error(tool_name: &ToolName, error: &ToolRunError) -> String {
    let name = error.label();
    let detail = match name {
        "StreamInterrupted" => Some("provider response ended before completion"),
        "UnexpectedEndOfInput" => Some("incomplete JSON or internal response while parsing data"),
        "SyntaxError" => Some("invalid JSON syntax while parsing data"),
        "MissingField" => Some("required field missing while parsing data"),
        "InvalidEnumTag" => Some("invalid enum value while parsing data"),
        "UnknownField" => Some("unexpected field while parsing data"),
        "ImageTooLarge" => Some(trogonai_harness_images::IMAGE_TOO_LARGE_NOTICE),
        _ => execution_error_message(name),
    };
    let mut failure = ExecutionFailure::new(
        tool_name.clone(),
        if detail.is_some() {
            "Tool execution failed while parsing or preparing data"
        } else {
            "Tool execution failed"
        },
    )
    .with_detail(Detail::text("error", name));
    if let Some(detail) = detail {
        failure = failure.with_detail(Detail::text("detail", detail));
    }
    if let Some(suggestion) = tool_error_suggestion(name) {
        failure = failure.suggesting(suggestion);
    }
    failure.to_json()
}

fn tool_error_suggestion(error: &str) -> Option<&'static str> {
    match error {
        "UnexpectedEndOfInput" | "SyntaxError" => {
            Some("Check that the tool arguments are valid JSON and retry with corrected input.")
        }
        "MissingField" => Some("Add the required input field named by the tool schema, then retry."),
        "InvalidEnumTag" | "UnknownField" => {
            Some("Compare the input fields with the tool schema and retry with supported values.")
        }
        "ImageTooLarge" => Some("Use a smaller image or reduce the image before retrying."),
        _ => execution_error_suggestion(error),
    }
}

/// Plain text shown when prompt processing itself fails.
#[must_use]
pub fn format_error_body(context: &str, failure: &PromptFailure) -> String {
    match failure.kind() {
        PromptFailureKind::ConnectionSetupTimedOut => "Connection setup timed out after 30 seconds.".to_owned(),
        PromptFailureKind::TlsInitializationFailed => {
            "Connection setup failed: TLS could not be initialized.".to_owned()
        }
        PromptFailureKind::StreamInterrupted => format!(
            "{context}: provider response ended before completion ({})",
            failure.name()
        ),
        PromptFailureKind::UnexpectedEndOfInput => format!(
            "{context}: incomplete JSON or internal response while parsing data ({})",
            failure.name()
        ),
        PromptFailureKind::SyntaxError => {
            format!("{context}: invalid JSON syntax while parsing data ({})", failure.name())
        }
        PromptFailureKind::MissingField => format!(
            "{context}: required field missing while parsing data ({})",
            failure.name()
        ),
        PromptFailureKind::InvalidEnumTag => {
            format!("{context}: invalid enum value while parsing data ({})", failure.name())
        }
        PromptFailureKind::UnknownField => {
            format!("{context}: unexpected field while parsing data ({})", failure.name())
        }
        PromptFailureKind::ImageTooLarge => format!(
            "{context}: {} ({})",
            trogonai_harness_images::IMAGE_TOO_LARGE_NOTICE,
            failure.name()
        ),
        PromptFailureKind::McpInputTimedOut => format!(
            "{context}: {} ({})",
            execution_error_message(failure.name()).unwrap_or("MCP elicitation timed out while user input was pending"),
            failure.name()
        ),
        PromptFailureKind::RouteRecoveryStopped | PromptFailureKind::Other => {
            format!("{context}: {}", failure.name())
        }
    }
}

#[cfg(test)]
mod tests;
