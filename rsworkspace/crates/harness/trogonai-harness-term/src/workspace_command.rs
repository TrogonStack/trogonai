//! How the terminal asks about a call that runs a command in the workspace.
//!
//! The terminal cannot read the workspace, so it cannot tell what the
//! repository's git config would make a command run. The host can, and the
//! terminal asks it for every such call that a person is asked about.

use trogonai_harness_contracts::{PermissionTarget, Tool};
use trogonai_harness_permissions::PermissionRequest;
use trogonai_harness_types::ToolCall;

use crate::bindings::trogonstack::trogonai::workspace::{self, WorkspaceError};

/// What the host says a command would make git run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostGitPrograms {
    pub programs: Vec<String>,
    pub incomplete: bool,
}

/// The command line `call` runs in the workspace, when `tool` runs one.
pub(crate) fn command_line(tool: &dyn Tool, call: &ToolCall) -> Option<String> {
    if !runs_a_command(tool) {
        return None;
    }
    command_argument(&call.arguments_json)
}

/// Whether `tool` runs a command in the workspace.
pub(crate) fn runs_a_command(tool: &dyn Tool) -> bool {
    tool.spec().permission_target == PermissionTarget::CommandCwd
}

/// The `command` argument of a call whose arguments are `arguments_json`.
pub(crate) fn command_argument(arguments_json: &str) -> Option<String> {
    let arguments: serde_json::Value = serde_json::from_str(arguments_json).ok()?;
    arguments.get("command")?.as_str().map(str::to_owned)
}

/// The question about `call`, which runs `command` in the workspace.
///
/// The person sees the command line, and beside it what the host found the
/// repository's git config would make it run. When the host could not say,
/// they are told nothing about that.
pub(crate) fn question(call: &ToolCall, command: String, shown: Option<HostGitPrograms>) -> Option<PermissionRequest> {
    let request = PermissionRequest::new(0, crate::interaction::label(call))
        .ok()?
        .about_a_command(command);
    Some(match shown {
        Some(shown) => request.showing_repository_git_programs(shown.programs, shown.incomplete),
        None => request,
    })
}

/// Asks the host what `command` would make git run in the workspace.
///
/// A host without a workspace, or one that will not say, gives nothing. A
/// host that tried and failed gives an empty list that admits it may miss
/// something, so the person is not told the command runs nothing.
pub(crate) async fn host_git_programs(command: &str) -> Option<HostGitPrograms> {
    match workspace::git_programs(command.to_owned()).await {
        Ok(found) => Some(HostGitPrograms {
            programs: found.programs,
            incomplete: found.incomplete,
        }),
        Err(WorkspaceError::Unavailable | WorkspaceError::Denied) => None,
        Err(_) => Some(HostGitPrograms {
            programs: Vec::new(),
            incomplete: true,
        }),
    }
}

// A credential, UTF-8 scalar or control sequence can straddle host chunks.
// Redact complete lines per stream before writing any bytes to the transcript.
#[derive(Default)]
struct Lines([Vec<u8>; 2]);

impl Lines {
    fn take(&mut self, stream: trogonai_harness_tooling::Stream, bytes: &[u8]) -> Option<String> {
        let pending = &mut self.0[stream.index()];
        pending.extend_from_slice(bytes);
        let end = pending.iter().rposition(|byte| *byte == b'\n')? + 1;
        let text = crate::rendering::feedback::redacted(&String::from_utf8_lossy(&pending[..end]));
        pending.drain(..end);
        Some(text)
    }

    fn finish(&mut self, stream: trogonai_harness_tooling::Stream) -> Option<String> {
        if self.0[stream.index()].is_empty() {
            return None;
        }
        self.take(stream, b"\n")
    }
}

pub(crate) async fn run(
    runtime: &crate::Runtime,
    lifecycle: &trogonai_harness_types::ToolLifecycleId,
    request: crate::WitToolCall,
) -> Result<crate::bindings::trogonstack::trogonai::host_tools::ToolResult, crate::HostToolError> {
    use crate::bindings::trogonstack::trogonai::terminal_host::{self, CommandEvent};
    use trogonai_harness_tooling::Stream;
    use wit_bindgen::rt::async_support::StreamResult;

    let mut events = terminal_host::run_command(request).await?;
    let mut lines = Lines::default();
    let render = |stream, text: &str| {
        runtime
            .rendering
            .borrow_mut()
            .stream_command_output(lifecycle, stream, text.as_bytes())
            .map_err(|_| crate::HostToolError::Failed)
    };
    loop {
        let (status, batch) = events.read(Vec::with_capacity(1)).await;
        for item in batch {
            let (stream, bytes) = match item? {
                CommandEvent::Stdout(bytes) => (Stream::Stdout, bytes),
                CommandEvent::Stderr(bytes) => (Stream::Stderr, bytes),
                CommandEvent::Truncated => {
                    lines = Lines::default();
                    render(Stream::Stderr, "[command output truncated for display]\n")?;
                    continue;
                }
                CommandEvent::Finished(result) => {
                    for stream in [Stream::Stdout, Stream::Stderr] {
                        if let Some(text) = lines.finish(stream) {
                            render(stream, &text)?;
                        }
                    }
                    return Ok(result);
                }
            };
            if let Some(text) = lines.take(stream, &bytes) {
                render(stream, &text)?;
            }
        }
        match status {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped => return Err(crate::HostToolError::Failed),
            StreamResult::Cancelled => return Err(crate::HostToolError::Cancelled),
        }
    }
}

#[cfg(test)]
mod tests;
