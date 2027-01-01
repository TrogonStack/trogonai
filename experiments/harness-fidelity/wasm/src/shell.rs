//! Small, closed shell grammar for the configuration trial. Both shell surfaces
//! operate on the same in-guest workspace as the file tools.

use std::path::PathBuf;
use std::sync::Mutex;

use crate::trogon::trial::utility::{self, Connector, Operation, Step};
use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};
use trogonai_harness_contracts::{ToolError, ToolOutcome};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{
    Command, ExitStatus, FileReadLimit, FileSystem, LeafName, OutputCompleteness, ProcessError,
    ProcessOutput, ProcessSpawn,
};
use trogonai_harness_tooling::command_contract::{CommandStatus, format_output_with_status};
use trogonai_harness_tools::terminal::{CapturedCommand, CapturedCommands};

const MAX_BYTES: usize = 256 * 1024;
const MAX_COMMAND_BYTES: usize = 4096;
const MAX_STEPS: usize = 8;
const MAX_CALLS: usize = 32;

pub struct Shell {
    files: MemoryFileSystem,
    root: PathBuf,
    allow_mutation: bool,
    captures: Mutex<Vec<Value>>,
}

impl Shell {
    pub fn new(files: MemoryFileSystem, root: impl Into<PathBuf>, allow_mutation: bool) -> Self {
        Self {
            files,
            root: root.into(),
            allow_mutation,
            captures: Mutex::default(),
        }
    }

    pub fn captures(&self) -> Vec<Value> {
        self.captures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    async fn evaluate(&self, command: &Command, capture: &mut Capture) -> Result<i32> {
        ensure!(
            command.cwd.as_ref() == Some(&self.root),
            "shell requires the granted workspace root"
        );
        ensure!(command.stdin.is_none(), "shell stdin is unsupported");
        let script = script(command)?;
        ensure!(
            script.len() <= MAX_COMMAND_BYTES,
            "command exceeds shell limit"
        );
        let steps = utility::compile(script).map_err(anyhow::Error::msg)?;
        ensure!(
            !steps.is_empty() && steps.len() <= MAX_STEPS,
            "invalid command count"
        );
        #[cfg(feature = "hosted")]
        crate::authority::check()?;
        let mut steps = steps.into_iter().peekable();
        let mut status = 0;
        let mut running = true;
        let mut pipe = None;
        while let Some(step) = steps.next() {
            // && and || associate left to right. Each pipeline is one operand.
            running = match step.connector {
                Connector::Always => true,
                Connector::OnSuccess => status == 0,
                Connector::OnFailure => status != 0,
                Connector::Pipe => running,
            };
            if !running {
                continue;
            }
            let (code, stdout) = self.execute_step(step, pipe.take(), capture).await?;
            status = code;
            if steps
                .peek()
                .is_some_and(|s| matches!(s.connector, Connector::Pipe))
            {
                pipe = Some(stdout);
            } else {
                ensure!(
                    capture.stdout.len() + stdout.len() <= MAX_BYTES,
                    "command output exceeds shell limit"
                );
                capture.stdout.push_str(&stdout);
            }
        }
        Ok(status)
    }

    async fn read(&self, name: &LeafName) -> Result<String> {
        let path = self.root.join(name.as_str());
        ensure!(
            self.files.read_link(&path).await?.is_none()
                && self.files.canonicalize(&path).await? == path,
            "shell refuses symbolic links"
        );
        let bytes = self
            .files
            .read_prefix_bounded(&path, FileReadLimit::new(MAX_BYTES + 1))
            .await?;
        ensure!(
            bytes.len() <= MAX_BYTES,
            "file too large for the trial shell"
        );
        Ok(String::from_utf8(bytes)?)
    }

    async fn execute_step(
        &self,
        step: Step,
        pipe: Option<String>,
        capture: &mut Capture,
    ) -> Result<(i32, String)> {
        let name = step.file.map(LeafName::new).transpose()?;
        let mutating = matches!(step.action, Operation::Substitute(_));
        ensure!(
            !mutating || self.allow_mutation,
            "workspace mutation denied"
        );
        ensure!(
            matches!(step.connector, Connector::Pipe) == pipe.is_some(),
            "invalid pipe"
        );
        let input = match (name.as_ref(), pipe, &step.action) {
            (Some(name), None, _) => self.read(name).await?,
            (None, Some(text), _) if !mutating => text,
            (None, None, Operation::Echo(_) | Operation::Fail | Operation::Succeed) => {
                String::new()
            }
            _ => bail!("invalid command input"),
        };
        let mut result = utility::execute(&step.action, &input).map_err(anyhow::Error::msg)?;
        let operation = match step.action {
            Operation::Cat => "cat",
            Operation::ExactLine(_) | Operation::FixedString(_) => "grep",
            Operation::Head(_) => "head",
            Operation::Tail(_) => "tail",
            Operation::CountLines | Operation::CountBytes => {
                if let Some(name) = &name {
                    result.stdout = format!("{} {name}\n", result.stdout.trim_end());
                }
                "wc"
            }
            Operation::Echo(_) => "echo",
            Operation::Succeed => "true",
            Operation::Fail => "false",
            Operation::Substitute(_) => "sed",
        };
        capture.operations.push(
            json!({"utility": operation, "file": name.as_ref().map(LeafName::as_str), "exit_code": result.exit_code}),
        );
        ensure!(
            result.stdout.len() <= MAX_BYTES,
            "command output exceeds shell limit"
        );
        if let Some(edited) = result.proposed_write {
            ensure!(
                mutating && self.allow_mutation && result.exit_code == 0,
                "unauthorized write proposal"
            );
            ensure!(edited.len() <= MAX_BYTES, "edit exceeds shell limit");
            #[cfg(feature = "hosted")]
            crate::authority::check()?;
            let name = name.ok_or_else(|| anyhow::anyhow!("missing write target"))?;
            self.files
                .write(&self.root.join(name.as_str()), edited.as_bytes())
                .await?;
            capture.writes.push(name.to_string());
        }
        Ok((result.exit_code, result.stdout))
    }
}

#[derive(Default)]
struct Capture {
    stdout: String,
    writes: Vec<String>,
    operations: Vec<Value>,
}

#[async_trait]
impl ProcessSpawn for Shell {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        if command.args.iter().map(String::len).sum::<usize>() > MAX_COMMAND_BYTES + 512
            || self
                .captures
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len()
                >= MAX_CALLS
        {
            return Err(ProcessError::SpawnFailed(
                "trial shell budget exhausted".into(),
            ));
        }
        let mut capture = Capture::default();
        let result = self.evaluate(&command, &mut capture).await;
        let record = json!({
            "program": command.program, "args": command.args,
            "command": command.args.last(), "stdout": capture.stdout, "stderr": "",
            "exit_code": result.as_ref().ok(), "writes": capture.writes,
            "operations": capture.operations,
            "error": result.as_ref().err().map(ToString::to_string),
        });
        self.captures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record);
        Ok(ProcessOutput {
            status: ExitStatus::Code(result.map_err(|e| ProcessError::SpawnFailed(e.to_string()))?),
            stdout: capture.stdout.into_bytes(),
            stderr: Vec::new(),
            completeness: OutputCompleteness::Complete,
        })
    }
}

#[async_trait]
impl CapturedCommands for Shell {
    async fn execute(&self, command: CapturedCommand) -> Result<ToolOutcome, ToolError> {
        if command.profile.is_some() {
            return Err(ToolError::Unsupported(
                "shell profiles are unavailable".to_owned(),
            ));
        }
        let text = command.command.as_str();
        let invocation = Command::new("bash")
            .current_dir(&command.cwd)
            .arg("-c")
            .arg(text);
        let output = self
            .run(invocation)
            .await
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        let ExitStatus::Code(code) = output.status else {
            return Err(ToolError::Failed("shell interrupted".to_owned()));
        };
        let result = format_output_with_status(
            text,
            command.cwd.display().to_string(),
            CommandStatus::ExitCode(i64::from(code)),
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
            None,
            output.completeness.is_incomplete(),
        );
        Ok(ToolOutcome::text(result.output))
    }
}

// BashTool passes the command as $1 through a fixed wrapper. In the closed
// grammar there is no environment expansion or startup file access.
fn script(command: &Command) -> Result<&str> {
    const LOGIN: &str = r#"exec 2>&1; exec bash -lc "$1""#;
    const NONLOGIN: &str = r#"exec 2>&1; exec "$BASH" -c "$1""#;
    const OFFLINE: &str = r#"case "$PI_OFFLINE" in 1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]) export PI_OFFLINE=1 PI_SKIP_VERSION_CHECK=1;; esac; "#;
    ensure!(command.program == "bash", "unsupported shell program");
    match command.args.as_slice() {
        [flag, text] if flag == "-c" => Ok(text),
        [flag, wrapper, shell, text] if flag == "-c" && shell == "bash" => {
            let login = wrapper
                .strip_prefix("unset FREEHAND_SESSION; ")
                .unwrap_or(wrapper);
            let pi = wrapper
                .strip_prefix("unset PI_SESSION_FILE PI_PROVIDER PI_MODEL PI_REASONING_LEVEL; ")
                .or_else(|| wrapper.strip_prefix("unset PI_REASONING_LEVEL; "))
                .unwrap_or(wrapper);
            ensure!(
                login == LOGIN || wrapper == NONLOGIN || pi.strip_prefix(OFFLINE) == Some(NONLOGIN),
                "unsupported Bash wrapper"
            );
            Ok(text)
        }
        _ => bail!("unsupported Bash invocation"),
    }
}

mod proof;
pub use proof::probe;

#[cfg(test)]
mod tests;
