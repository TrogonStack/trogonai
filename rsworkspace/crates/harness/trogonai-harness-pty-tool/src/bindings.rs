wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/pty-tool",
    generate_all,
});

use exports::trogonstack::trogonai_tool::tool::Guest;
use trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
use trogonstack::trogonai_tool::execution_values::{
    Command, ExecutionError, ExitStatus, ParentEnvironment, TerminalSize,
};
use trogonstack::trogonai_tool::pty::{self, Event, Launch};
use trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, Definition, LabelArgKind, Outcome, PermissionTarget,
    Presentation, Risk,
};

use crate::constants::{COLUMNS, DEFAULT_TIMEOUT_MILLIS, DESCRIPTION, NAME, RESULT_NOTICE, ROWS, SCHEMA};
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
                action_label: "Running".to_owned(),
                completed_action_label: "Ran".to_owned(),
                label_arg_kind: LabelArgKind::Command,
                label_arg_default: "terminal command".to_owned(),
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
        let input = parse_input(&request.input_json)?;

        let has_input = input.input.is_some();
        let session = pty::open(Launch {
            command: Command {
                program: "sh".to_owned(),
                args: vec!["-c".to_owned(), input.command],
                cwd: None,
                env: Vec::new(),
                parent_environment: ParentEnvironment::Cleared,
                timeout_millis: Some(input.timeout_millis),
                stdin: input.input,
            },
            size: TerminalSize {
                columns: COLUMNS,
                rows: ROWS,
            },
            bootstrap: None,
        })
        .await
        .map_err(|error| start_error(&error))?;

        let result = drive(&context, &session, has_input).await;
        let _ = session.close().await;
        let run = result?;
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }

        let max_result_bytes = usize::try_from(context.info().limits.max_result_bytes).unwrap_or(usize::MAX);
        Ok(Outcome {
            content: report(&run, max_result_bytes),
            images: Vec::new(),
            is_error: run.stopped.is_some(),
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            observations: None,
        })
    }
}

enum Stopped {
    OutputCap,
    TimedOut,
}

struct Run {
    output: Vec<u8>,
    status: Option<ExitStatus>,
    stopped: Option<Stopped>,
}

async fn drive(context: &Invocation, session: &pty::Session, has_input: bool) -> Result<Run, CallError> {
    if has_input {
        session.close_input().await.map_err(|error| run_error(&error))?;
    }
    let mut run = Run {
        output: Vec::new(),
        status: None,
        stopped: None,
    };
    loop {
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        match session.next_event().await {
            Ok(Some(Event::Output(bytes))) => run.output.extend_from_slice(&bytes),
            Ok(Some(Event::Lifecycle(_))) => {}
            Ok(Some(Event::Ended(status))) => {
                run.status = Some(status);
                return Ok(run);
            }
            Ok(None) => return Ok(run),
            Err(ExecutionError::Denied) => {
                run.stopped = Some(Stopped::OutputCap);
                return Ok(run);
            }
            Err(ExecutionError::TimedOut) => {
                run.stopped = Some(Stopped::TimedOut);
                return Ok(run);
            }
            Err(error) => return Err(run_error(&error)),
        }
    }
}

struct Input {
    command: String,
    input: Option<Vec<u8>>,
    timeout_millis: u64,
}

fn parse_input(input_json: &str) -> Result<Input, CallError> {
    let input: Value =
        serde_json::from_str(input_json).map_err(|error| CallError::InvalidArguments(error.to_string()))?;
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.is_empty())
        .ok_or_else(|| CallError::InvalidArguments("command must be a non-empty string".to_owned()))?;
    let text = match input.get("input") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| CallError::InvalidArguments("input must be a string".to_owned()))?,
        ),
    };
    let timeout_millis = match input.get("timeoutMs") {
        None => DEFAULT_TIMEOUT_MILLIS,
        Some(value) => value
            .as_u64()
            .filter(|value| (1..=u64::from(u32::MAX)).contains(value))
            .ok_or_else(|| {
                CallError::InvalidArguments("timeoutMs must be an integer from 1 to 4294967295".to_owned())
            })?,
    };
    Ok(Input {
        command: command.to_owned(),
        input: text
            .filter(|text| !text.is_empty())
            .map(|text| text.as_bytes().to_vec()),
        timeout_millis,
    })
}

fn report(run: &Run, max_result_bytes: usize) -> String {
    let mut output = String::from_utf8_lossy(&run.output).replace("\r\n", "\n");
    match (&run.status, &run.stopped) {
        (Some(ExitStatus::Code(code)), _) => {
            output.push_str(&format!("\n[exit code: {code}]"));
        }
        (Some(ExitStatus::Signal(signal)), _) => {
            output.push_str(&format!("\n[terminated by signal: {signal}]"));
        }
        (None, Some(Stopped::OutputCap)) => {
            output.push_str("\n[output limit reached: the command was killed]");
        }
        (None, Some(Stopped::TimedOut)) => {
            output.push_str("\n[timed out: the command was killed]");
        }
        (None, None) => output.push_str("\n[the terminal closed without reporting a status]"),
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
        ExecutionError::Denied => {
            CallError::Denied("the host refused to run this command or open another terminal".to_owned())
        }
        ExecutionError::Cancelled => CallError::Cancelled,
        ExecutionError::NotFound => CallError::Failed("the shell was not found".to_owned()),
        other => CallError::Failed(format!("the terminal could not start: {other:?}")),
    }
}

fn run_error(error: &ExecutionError) -> CallError {
    match error {
        ExecutionError::Cancelled => CallError::Cancelled,
        other => CallError::Failed(format!("the terminal failed: {other:?}")),
    }
}

export!(Component);
