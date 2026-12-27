use trogon_sandbox_contract::{CommandOutput, CommandTimeoutStatus, OutputStream, OutputTruncation, RunCommandRequest};
use trogon_sandbox_protocol::{DEFAULT_MAX_OUTPUT_BYTES, RedactionSet, StreamRedactor, effective_max_output_bytes};
use trogon_sandbox_wasmkernel_protocol::Exit;

use crate::commands::OutputPublisher;
use crate::commands::kept_output::KeptOutput;
use crate::constants::SIGKILL;
use crate::host::OutputSink;

/// Everything a command prints, on its way to the reply and to whoever follows it.
pub(crate) struct RunOutput {
    stdout: Stream,
    stderr: Stream,
    publisher: Option<OutputPublisher>,
}

struct Stream {
    redactor: StreamRedactor,
    kept: KeptOutput,
}

impl RunOutput {
    pub(crate) fn new(request: &RunCommandRequest, publisher: Option<OutputPublisher>) -> Self {
        let max_bytes = effective_max_output_bytes(request.max_output_bytes, DEFAULT_MAX_OUTPUT_BYTES);
        let redaction = RedactionSet::from_request_values(&request.redact_values);
        let stream = |stream| Stream {
            redactor: redaction.stream(),
            kept: KeptOutput::new(stream, request.output_retention, max_bytes),
        };
        Self {
            stdout: stream(OutputStream::Stdout),
            stderr: stream(OutputStream::Stderr),
            publisher,
        }
    }

    /// The reply of a command that ended with `exit`, or what is left to do for one whose end is not known.
    pub(crate) async fn finish(self, exit: Option<Exit>) -> Option<CommandOutput> {
        let mut publisher = self.publisher;
        let mut rest = |stream, of: Stream| {
            let mut kept = of.kept;
            let last = of.redactor.finish();
            kept.push(&last);
            if let Some(publisher) = &mut publisher {
                publisher.offer(stream, last);
            }
            kept.finish()
        };
        let (stdout, stdout_truncated) = rest(OutputStream::Stdout, self.stdout);
        let (stderr, stderr_truncated) = rest(OutputStream::Stderr, self.stderr);
        let code = exit.map(exit_code);
        if let Some(publisher) = publisher {
            publisher.finish(code).await;
        }
        Some(CommandOutput {
            exit_code: code?,
            stdout,
            stderr,
            timed_out: CommandTimeoutStatus::from(exit == Some(Exit::TimedOut)),
            truncated: OutputTruncation::from(stdout_truncated.is_truncated() || stderr_truncated.is_truncated()),
        })
    }
}

impl OutputSink for RunOutput {
    fn push(&mut self, stream: OutputStream, data: &[u8]) {
        let of = match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        };
        let shown = of.redactor.push(data);
        of.kept.push(&shown);
        if let Some(publisher) = &mut self.publisher {
            publisher.offer(stream, shown);
        }
    }
}

pub(crate) fn exit_code(exit: Exit) -> i32 {
    match exit {
        Exit::Status(status) => status.into(),
        Exit::Signal(signal) => signal_exit_code(signal),
        Exit::TimedOut => CommandOutput::TIMED_OUT_EXIT_CODE,
        // The host ends an interrupted command's group with SIGKILL.
        Exit::Interrupted => signal_exit_code(SIGKILL),
    }
}

/// What a shell reports for a program a signal ended, which is also what the contract asks for.
fn signal_exit_code(signal: u8) -> i32 {
    128 + i32::from(signal)
}

#[cfg(test)]
mod tests;
