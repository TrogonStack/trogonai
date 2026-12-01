wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/check-tool",
    generate_all,
});

use exports::trogonstack::trogonai_tool::tool::Guest;
use trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
use trogonstack::trogonai_tool::check_receipts::{self, DeclaredCheck, Receipt, ReceiptError};
use trogonstack::trogonai_tool::execution_values::{Command, ExecutionError, ExitStatus, ParentEnvironment};
use trogonstack::trogonai_tool::process::{self, Event};
use trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, ContentHash, Definition, LabelArgKind, Outcome,
    PermissionTarget, Presentation, Risk, WorkspaceError, WorkspacePath,
};
use trogonstack::trogonai_tool::workspace_read;

use crate::constants::{DESCRIPTION, FINGERPRINT_DOMAIN, MAX_OUTPUT_BYTES, NAME, SCHEMA};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        Definition {
            name: NAME.to_owned(),
            description: DESCRIPTION.to_owned(),
            input_schema_json: SCHEMA.to_owned(),
            // A declared check is the person's command, and nothing stops
            // one from writing: it is rated as `workspace_execute` is.
            risk: Risk::Irreversible,
            approval_policy: ApprovalPolicy::Standard,
            permission_target: PermissionTarget::ToolName,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: None,
            advertised: true,
            guidance: None,
            presentation: Presentation {
                activity: ActivityKind::Command,
                action_label: "Checking".to_owned(),
                completed_action_label: "Checked".to_owned(),
                label_arg_kind: LabelArgKind::Name,
                label_arg_default: "declared check".to_owned(),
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
        ensure_not_cancelled(&context)?;
        let declared = check_receipts::declared();
        let check = select(&request.input_json, &declared)?;
        let workspace = context
            .info()
            .workspaces
            .first()
            .map(|workspace| workspace.value.clone())
            .ok_or_else(|| CallError::Failed("no workspace was admitted".to_owned()))?;

        // Each step below may hash large files, so a call cancelled meanwhile
        // stops here: it neither reuses a pass nor starts the check.
        let identity = check_receipts::program_identity(check.name.clone()).await;
        ensure_not_cancelled(&context)?;
        let program = match identity {
            Ok(identity) => identity,
            Err(error) => return Ok(unavailable(&check, &receipt_reason(error))),
        };
        let before = snapshot(&check, &program, &workspace).await;
        ensure_not_cancelled(&context)?;
        if let Ok(known) = &before {
            let found = check_receipts::find(check.name.clone()).await;
            ensure_not_cancelled(&context)?;
            if let Ok(Some(receipt)) = found
                && receipt.fingerprint.sha256 == known.fingerprint.sha256
            {
                return Ok(answer(&check, receipt.exit_code, &receipt.output, Reuse::Reused));
            }
        }

        let (code, output) = run(&context, &check).await?;
        // Record only what was checked: no input may have been written or
        // replaced during the run, and the program must be the same.
        let reuse = match &before {
            Err(error) => Reuse::Unrecordable(input_reason(error)),
            Ok(_) if code != 0 => Reuse::NotRecorded,
            Ok(known) => match recordable(&check, known, &workspace).await {
                Ok(()) => {
                    let receipt = Receipt {
                        fingerprint: known.fingerprint.clone(),
                        exit_code: code,
                        output: output.clone(),
                    };
                    match check_receipts::save(check.name.clone(), receipt).await {
                        Ok(()) => Reuse::Recorded,
                        Err(error) => Reuse::Unrecordable(receipt_reason(error)),
                    }
                }
                Err(reason) => Reuse::Unrecordable(reason),
            },
        };
        Ok(answer(&check, code, &output, reuse))
    }
}

fn ensure_not_cancelled(context: &Invocation) -> Result<(), CallError> {
    if context.cancelled() {
        Err(CallError::Cancelled)
    } else {
        Ok(())
    }
}

enum Reuse {
    Reused,
    Recorded,
    NotRecorded,
    Unrecordable(String),
}

fn select(input_json: &str, declared: &[DeclaredCheck]) -> Result<DeclaredCheck, CallError> {
    let input: Value =
        serde_json::from_str(input_json).map_err(|error| CallError::InvalidArguments(error.to_string()))?;
    let names = || {
        declared
            .iter()
            .map(|check| format!("`{}`", check.name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let name = input
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| CallError::InvalidArguments(format!("name must be one of the declared checks: {}", names())))?;
    declared
        .iter()
        .find(|check| check.name == name)
        .cloned()
        .ok_or_else(|| {
            CallError::InvalidArguments(if declared.is_empty() {
                "no check is declared in settings".to_owned()
            } else {
                format!("no check is named `{name}`; the declared checks are {}", names())
            })
        })
}

/// Why a declared input could not be fingerprinted.
#[derive(Debug, thiserror::Error)]
enum InputError {
    #[error("input `{input}` is missing")]
    Missing { input: String },
    #[error("input `{input}` is not a file")]
    NotAFile { input: String },
    #[error("input `{input}` could not be read")]
    Unreadable { input: String, source: WorkspaceError },
}

impl InputError {
    fn new(input: &str, source: WorkspaceError) -> Self {
        let input = input.to_owned();
        match source {
            WorkspaceError::NotFound => Self::Missing { input },
            WorkspaceError::WrongKind => Self::NotAFile { input },
            source => Self::Unreadable { input, source },
        }
    }
}

/// What a check depended on at one moment.
struct Snapshot {
    /// What a receipt is matched by. Content alone, so a receipt still applies
    /// after a file is rewritten with the same bytes.
    fingerprint: ContentHash,
    /// Which file each input was and when it was last written, so an input
    /// edited and restored during the run is noticed. Compared within one call
    /// and never recorded.
    writes: Vec<InputWrite>,
}

impl Snapshot {
    fn unchanged_since(&self, earlier: &Self) -> bool {
        self.fingerprint.sha256 == earlier.fingerprint.sha256 && self.writes == earlier.writes
    }
}

#[derive(PartialEq)]
struct InputWrite {
    identity: Vec<u8>,
    modified_unix_millis: Option<u64>,
}

/// `check` as the workspace holds it now, or the first declared input that
/// cannot be read.
async fn snapshot(check: &DeclaredCheck, program: &ContentHash, workspace: &str) -> Result<Snapshot, InputError> {
    let mut hasher = Sha256::new();
    field(&mut hasher, FINGERPRINT_DOMAIN);
    field(&mut hasher, check.program.as_bytes());
    field(&mut hasher, &program.sha256);
    field(&mut hasher, &(check.args.len() as u64).to_le_bytes());
    for arg in &check.args {
        field(&mut hasher, arg.as_bytes());
    }
    field(&mut hasher, &(check.inputs.len() as u64).to_le_bytes());
    let mut writes = Vec::with_capacity(check.inputs.len());
    for input in &check.inputs {
        let metadata = workspace_read::stat(WorkspacePath {
            workspace_id: workspace.to_owned(),
            relative_path: input.clone(),
        })
        .await
        .map_err(|source| InputError::new(input, source))?;
        if metadata.kind != workspace_read::EntryKind::File {
            return Err(InputError::NotAFile { input: input.clone() });
        }
        field(&mut hasher, input.as_bytes());
        field(&mut hasher, &metadata.revision.content);
        writes.push(InputWrite {
            identity: metadata.revision.identity,
            modified_unix_millis: metadata.modified_unix_millis,
        });
    }
    Ok(Snapshot {
        fingerprint: ContentHash {
            sha256: hasher.finalize().to_vec(),
        },
        writes,
    })
}

/// Whether the run that just ended may be recorded against `before`, or why not.
async fn recordable(check: &DeclaredCheck, before: &Snapshot, workspace: &str) -> Result<(), String> {
    let program = check_receipts::program_identity(check.name.clone())
        .await
        .map_err(receipt_reason)?;
    let after = snapshot(check, &program, workspace)
        .await
        .map_err(|error| input_reason(&error))?;
    if after.unchanged_since(before) {
        Ok(())
    } else {
        Err("the program or an input changed while the check ran".to_owned())
    }
}

/// Length-prefixed, so no two different field lists hash alike.
fn field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

async fn run(context: &Invocation, check: &DeclaredCheck) -> Result<(i32, String), CallError> {
    let running = process::start(Command {
        program: check.program.clone(),
        args: check.args.clone(),
        cwd: None,
        env: Vec::new(),
        parent_environment: ParentEnvironment::Cleared,
        timeout_millis: Some(check.timeout_millis),
        stdin: None,
    })
    .await
    .map_err(|error| start_error(&error))?;
    let mut events = running
        .events()
        .map_err(|error| CallError::Failed(format!("check events: {error:?}")))?;
    let mut output = Vec::new();
    let status = loop {
        let event = events.next().await;
        // The host stops the child of a cancelled call itself, so whatever the
        // child then reports is the cancellation, not the check's own result.
        if context.cancelled() {
            running.cancel();
            return Err(CallError::Cancelled);
        }
        match event {
            Some(Ok(Event::Stdout(chunk) | Event::Stderr(chunk))) => {
                output.extend_from_slice(&chunk.bytes);
            }
            Some(Ok(Event::Exited(status))) => break status,
            Some(Err(error)) => return Err(run_error(&error, check)),
            None => {
                return Err(CallError::Failed(
                    "the check ended without reporting a status".to_owned(),
                ));
            }
        }
    };
    running.wait().await.map_err(|error| run_error(&error, check))?;
    let code = match status {
        ExitStatus::Code(code) => code,
        ExitStatus::Signal(signal) => {
            return Err(CallError::Failed(format!(
                "the check was terminated by signal {signal}"
            )));
        }
    };
    Ok((code, String::from_utf8_lossy(&output).into_owned()))
}

fn answer(check: &DeclaredCheck, code: i32, output: &str, reuse: Reuse) -> Outcome {
    let verdict = if code == 0 { "passed" } else { "failed" };
    let mut content = format!("Check `{}` {verdict} (exit code {code}).", check.name);
    let inputs = check
        .inputs
        .iter()
        .map(|input| format!("`{input}`"))
        .collect::<Vec<_>>()
        .join(", ");
    match reuse {
        Reuse::Reused => content.push_str(&format!(
            "\nReused: the program, its arguments and the declared inputs ({inputs}) are \
             unchanged since this result was recorded, so the check did not run again."
        )),
        Reuse::Recorded => content.push_str(&format!(
            "\nRecorded: this pass will be reused while the program, its arguments and the \
             declared inputs ({inputs}) stay unchanged."
        )),
        Reuse::NotRecorded => {}
        Reuse::Unrecordable(reason) => {
            content.push_str(&format!("\nNot recorded for reuse: {reason}."));
        }
    }
    let output = output.trim_end();
    if !output.is_empty() {
        content.push_str("\nOutput:\n");
        content.push_str(fit(output));
    }
    Outcome {
        content,
        images: Vec::new(),
        is_error: false,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        observations: None,
    }
}

fn unavailable(check: &DeclaredCheck, reason: &str) -> Outcome {
    Outcome {
        content: format!("Check `{}` could not run: {reason}. Its result is unknown.", check.name),
        images: Vec::new(),
        is_error: true,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        observations: None,
    }
}

fn fit(output: &str) -> &str {
    if output.len() <= MAX_OUTPUT_BYTES {
        return output;
    }
    let mut end = MAX_OUTPUT_BYTES;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    &output[..end]
}

fn input_reason(error: &InputError) -> String {
    match error {
        InputError::Unreadable { source, .. } => format!("{error}: {}", source.name()),
        InputError::Missing { .. } | InputError::NotAFile { .. } => error.to_string(),
    }
}

fn receipt_reason(error: ReceiptError) -> String {
    match error {
        ReceiptError::UnknownCheck => "the check is no longer declared".to_owned(),
        ReceiptError::Unavailable(reason) => reason,
    }
}

fn start_error(error: &ExecutionError) -> CallError {
    match error {
        ExecutionError::Denied => CallError::Denied("the host refused to run this check".to_owned()),
        ExecutionError::Cancelled => CallError::Cancelled,
        other => CallError::Failed(format!("the check could not start: {other:?}")),
    }
}

fn run_error(error: &ExecutionError, check: &DeclaredCheck) -> CallError {
    match error {
        ExecutionError::Cancelled => CallError::Cancelled,
        ExecutionError::TimedOut => CallError::Failed(format!("the check timed out after {} ms", check.timeout_millis)),
        other => CallError::Failed(format!("the check failed: {other:?}")),
    }
}

export!(Component);
