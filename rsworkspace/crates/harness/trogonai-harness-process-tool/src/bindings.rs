wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/process-tool",
    generate_all,
});

use exports::trogonstack::trogonai_tool::tool::Guest;
use trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
use trogonstack::trogonai_tool::execution_values::{Command, ExecutionError, ExitStatus, ParentEnvironment};
use trogonstack::trogonai_tool::process::{self, Event, OutputChunk};
use trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, Definition, LabelArgKind, Outcome, PermissionTarget,
    Presentation, Risk,
};

use crate::constants::{DEFAULT_TIMEOUT_MILLIS, DESCRIPTION, NAME, RESULT_NOTICE, SCHEMA};
use serde_json::Value;

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        Definition {
            name: NAME.to_owned(),
            description: DESCRIPTION.to_owned(),
            input_schema_json: SCHEMA.to_owned(),
            risk: Risk::Irreversible,
            approval_policy: ApprovalPolicy::Standard,
            permission_target: PermissionTarget::CommandCwd,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: None,
            advertised: false,
            guidance: None,
            presentation: Presentation {
                activity: ActivityKind::Command,
                action_label: "Executing".to_owned(),
                completed_action_label: "Executed".to_owned(),
                label_arg_kind: LabelArgKind::Command,
                label_arg_default: "workspace command".to_owned(),
            },
            file_mutation: None,
        }
    }

    async fn call(context: Invocation, authority: ToolAuthority, request: CallRequest) -> Result<Outcome, CallError> {
        if !authority.valid() {
            return Err(CallError::Denied("tool authority was already consumed".to_owned()));
        }
        if authority.tool().value != NAME || request.name != NAME {
            return Err(CallError::Unsupported(format!(
                "this component only implements `{NAME}`"
            )));
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        let (command, timeout_millis) = parse_input(&request.input_json)?;

        let running = process::start(Command {
            program: "sh".to_owned(),
            args: vec!["-c".to_owned(), command],
            cwd: None,
            env: Vec::new(),
            parent_environment: ParentEnvironment::Cleared,
            timeout_millis: Some(timeout_millis),
            stdin: None,
        })
        .await
        .map_err(|error| start_error(&error))?;
        let mut events = running
            .events()
            .map_err(|error| CallError::Failed(format!("command events: {error:?}")))?;

        let mut stdout = Captured::default();
        let mut stderr = Captured::default();
        let status = loop {
            if context.cancelled() {
                running.cancel();
                return Err(CallError::Cancelled);
            }
            match events.next().await {
                Some(Ok(Event::Stdout(chunk))) => stdout.take(chunk),
                Some(Ok(Event::Stderr(chunk))) => stderr.take(chunk),
                Some(Ok(Event::Exited(status))) => break status,
                Some(Err(error)) => return Err(run_error(&error, timeout_millis)),
                None => {
                    return Err(CallError::Failed(
                        "the command ended without reporting a status".to_owned(),
                    ));
                }
            }
        };
        running
            .wait()
            .await
            .map_err(|error| run_error(&error, timeout_millis))?;

        let max_result_bytes = usize::try_from(context.info().limits.max_result_bytes).unwrap_or(usize::MAX);
        Ok(Outcome {
            content: report(&stdout, &stderr, status, max_result_bytes),
            images: Vec::new(),
            is_error: false,
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            observations: None,
        })
    }
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    total_bytes: u64,
    truncated: bool,
}

impl Captured {
    fn take(&mut self, chunk: OutputChunk) {
        self.bytes.extend_from_slice(&chunk.bytes);
        self.total_bytes = self.total_bytes.max(chunk.total_bytes);
        self.truncated |= chunk.truncated;
    }
}

fn parse_input(input_json: &str) -> Result<(String, u64), CallError> {
    let input: Value =
        serde_json::from_str(input_json).map_err(|error| CallError::InvalidArguments(error.to_string()))?;
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.is_empty())
        .ok_or_else(|| CallError::InvalidArguments("command must be a non-empty string".to_owned()))?;
    let timeout = match input.get("timeoutMs") {
        None => DEFAULT_TIMEOUT_MILLIS,
        Some(value) => value
            .as_u64()
            .filter(|value| u32::try_from(*value).is_ok())
            .ok_or_else(|| {
                CallError::InvalidArguments("timeoutMs must be an integer from 0 to 4294967295".to_owned())
            })?,
    };
    Ok((command.to_owned(), timeout))
}

fn report(stdout: &Captured, stderr: &Captured, status: ExitStatus, max_result_bytes: usize) -> String {
    let mut output = String::from_utf8_lossy(&stdout.bytes).into_owned();
    if !stderr.bytes.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&String::from_utf8_lossy(&stderr.bytes));
    }
    if stdout.truncated || stderr.truncated {
        output.push_str(&format!(
            "\n[output truncated: stdout {}/{} bytes, stderr {}/{} bytes]",
            stdout.bytes.len(),
            stdout.total_bytes,
            stderr.bytes.len(),
            stderr.total_bytes
        ));
    }
    match status {
        ExitStatus::Code(code) => output.push_str(&format!("\n[exit code: {code}]")),
        ExitStatus::Signal(signal) => {
            output.push_str(&format!("\n[terminated by signal: {signal}]"));
        }
    }
    fit(output, max_result_bytes)
}

fn fit(mut output: String, cap: usize) -> String {
    if output.len() <= cap {
        return output;
    }
    let mut end = cap.saturating_sub(RESULT_NOTICE.len()).min(output.len());
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    output.truncate(end);
    if RESULT_NOTICE.len() <= cap {
        output.push_str(RESULT_NOTICE);
    }
    output
}

fn start_error(error: &ExecutionError) -> CallError {
    match error {
        ExecutionError::Denied => CallError::Denied("the host refused to run this command".to_owned()),
        ExecutionError::Cancelled => CallError::Cancelled,
        ExecutionError::NotFound => CallError::Failed("the shell was not found".to_owned()),
        other => CallError::Failed(format!("the command could not start: {other:?}")),
    }
}

fn run_error(error: &ExecutionError, timeout_millis: u64) -> CallError {
    match error {
        ExecutionError::Cancelled => CallError::Cancelled,
        ExecutionError::TimedOut => CallError::Failed(format!("the command timed out after {timeout_millis} ms")),
        other => CallError::Failed(format!("the command failed: {other:?}")),
    }
}

export!(Component);
