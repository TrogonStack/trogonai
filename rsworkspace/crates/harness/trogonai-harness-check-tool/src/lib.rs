//! `check-tool` guest: `run_check` runs a check the person declared, and
//! reuses an earlier pass when nothing it depends on has changed.
//!
//! A check's fingerprint covers its program path and bytes, its arguments, and
//! the content of every declared input. A receipt is reused only for an equal
//! fingerprint, so an edit to an input, a new formatter binary or a changed
//! declaration runs the check again. Only a pass is recorded, and only when the
//! fingerprint taken after the run equals the one taken before it, so a file
//! edited while the check ran never yields a receipt for bytes that were not
//! checked. The host starts nothing but the exact declared command.

#![deny(unsafe_code)]

use serde_json::Value;
use sha2::{Digest, Sha256};

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings {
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
        PermissionTarget, Presentation, Risk, WorkspacePath,
    };
    use trogonstack::trogonai_tool::workspace_read;

    use super::{Digest, Sha256, Value};

    const NAME: &str = "run_check";
    const DESCRIPTION: &str = "Run a check the user declared in settings, such as a formatter \
        or lint check, on the current workspace. Pass the check's name. When the check's \
        program, arguments and declared input files are unchanged since a run that passed, \
        the earlier result is returned without running it again, and the result says so. A \
        check whose program is unavailable reports that instead of a result.";
    const SCHEMA: &str = r#"{"type":"object","properties":{"name":{"type":"string","description":"The declared check to run."}},"required":["name"],"additionalProperties":false}"#;
    const FINGERPRINT_DOMAIN: &[u8] = b"trogonai-check-receipt/1";
    const MAX_OUTPUT_BYTES: usize = 16 * 1024;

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

        async fn call(
            context: Invocation,
            authority: ToolAuthority,
            request: CallRequest,
        ) -> Result<Outcome, CallError> {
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
            let declared = check_receipts::declared();
            let check = select(&request.input_json, &declared)?;
            let workspace = context
                .info()
                .workspaces
                .first()
                .map(|workspace| workspace.value.clone())
                .ok_or_else(|| CallError::Failed("no workspace was admitted".to_owned()))?;

            let program = match check_receipts::program_identity(check.name.clone()).await {
                Ok(identity) => identity,
                Err(error) => return Ok(unavailable(&check, &receipt_reason(error))),
            };
            let before = fingerprint(&check, &program, &workspace).await;
            if let Ok(known) = &before
                && let Ok(Some(receipt)) = check_receipts::find(check.name.clone()).await
                && receipt.fingerprint.sha256 == known.sha256
            {
                return Ok(answer(&check, receipt.exit_code, &receipt.output, Reuse::Reused));
            }

            let (code, output) = run(&context, &check).await?;
            // Record only what was checked: the inputs must read the same
            // after the run as before it, and the program must be the same.
            let reuse = match &before {
                Err(missing) => Reuse::Unrecordable(format!("input `{missing}` is missing")),
                Ok(_) if code != 0 => Reuse::NotRecorded,
                Ok(known) => {
                    let after = match check_receipts::program_identity(check.name.clone()).await {
                        Ok(identity) => fingerprint(&check, &identity, &workspace).await.ok(),
                        Err(_) => None,
                    };
                    if after.as_ref().map(|hash| &hash.sha256) == Some(&known.sha256) {
                        let receipt = Receipt {
                            fingerprint: known.clone(),
                            exit_code: code,
                            output: output.clone(),
                        };
                        match check_receipts::save(check.name.clone(), receipt).await {
                            Ok(()) => Reuse::Recorded,
                            Err(error) => Reuse::Unrecordable(receipt_reason(error)),
                        }
                    } else {
                        Reuse::Unrecordable("an input changed while the check ran".to_owned())
                    }
                }
            };
            Ok(answer(&check, code, &output, reuse))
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
            .ok_or_else(|| {
                CallError::InvalidArguments(format!("name must be one of the declared checks: {}", names()))
            })?;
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

    /// The fingerprint of `check` as the workspace holds it now, or the first
    /// declared input that cannot be read.
    async fn fingerprint(check: &DeclaredCheck, program: &ContentHash, workspace: &str) -> Result<ContentHash, String> {
        let mut hasher = Sha256::new();
        field(&mut hasher, FINGERPRINT_DOMAIN);
        field(&mut hasher, check.program.as_bytes());
        field(&mut hasher, &program.sha256);
        field(&mut hasher, &(check.args.len() as u64).to_le_bytes());
        for arg in &check.args {
            field(&mut hasher, arg.as_bytes());
        }
        field(&mut hasher, &(check.inputs.len() as u64).to_le_bytes());
        for input in &check.inputs {
            let metadata = workspace_read::stat(WorkspacePath {
                workspace_id: workspace.to_owned(),
                relative_path: input.clone(),
            })
            .await
            .map_err(|_| input.clone())?;
            if metadata.kind != workspace_read::EntryKind::File {
                return Err(input.clone());
            }
            field(&mut hasher, input.as_bytes());
            field(&mut hasher, &metadata.revision.content);
        }
        Ok(ContentHash {
            sha256: hasher.finalize().to_vec(),
        })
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
            if context.cancelled() {
                running.cancel();
                return Err(CallError::Cancelled);
            }
            match events.next().await {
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
            ExecutionError::TimedOut => {
                CallError::Failed(format!("the check timed out after {} ms", check.timeout_millis))
            }
            other => CallError::Failed(format!("the check failed: {other:?}")),
        }
    }

    export!(Component);
}
