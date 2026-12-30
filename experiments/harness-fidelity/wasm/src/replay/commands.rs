//! Closed command language used by the frozen print-mode fixtures. No command
//! dispatches to a host process, even if a fixture introduces new syntax.

mod transcript;

use std::{cell::Cell, path::PathBuf, sync::Mutex, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};
use trogonai_harness_host::{
    CancelToken, Command, ExitStatus, OutputCompleteness, ProcessError, ProcessOutput,
    ProcessSpawn, RetainedProcess, memory::MemoryFileSystem,
};

const LOGIN: &str = r#"exec 2>&1; exec bash -lc "$1""#;
const NONLOGIN: &str = r#"exec 2>&1; exec "$BASH" -c "$1""#;
const OFFLINE: &str = r#"case "$PI_OFFLINE" in 1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]) export PI_OFFLINE=1 PI_SKIP_VERSION_CHECK=1;; esac; "#;

thread_local! {
    // The single-threaded guest runs the fixture commands serially. Measure
    // virtual sleeps independently of Wasmtime compilation and scheduling.
    static ELAPSED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

pub struct Commands {
    files: MemoryFileSystem,
    cwd: PathBuf,
    private: PathBuf,
    freehand: bool,
    controlled_shell: bool,
    captures: Mutex<Vec<Value>>,
}

#[derive(Default)]
struct Capture {
    output: String,
    elapsed: Duration,
    writes: Vec<&'static str>,
}

impl Commands {
    pub fn new(
        files: MemoryFileSystem,
        cwd: PathBuf,
        private: PathBuf,
        freehand: bool,
        controlled_shell: bool,
    ) -> Self {
        Self {
            files,
            cwd,
            private,
            freehand,
            controlled_shell,
            captures: Mutex::default(),
        }
    }

    pub fn stopwatch() -> Box<dyn FnOnce() -> Duration> {
        let start = ELAPSED.get();
        Box::new(move || ELAPSED.get().saturating_sub(start))
    }

    pub fn captures(&self) -> Vec<Value> {
        self.captures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn invocation<'a>(&self, command: &'a Command) -> Result<&'a str> {
        ensure!(
            command.cwd.as_ref() == Some(&self.cwd),
            "ungranted shell directory"
        );
        ensure!(
            command.program == "bash" && command.stdin.is_none(),
            "unsupported shell launch"
        );
        let [flag, wrapper, shell, script] = command.args.as_slice() else {
            bail!("unsupported shell arguments");
        };
        ensure!(
            flag == "-c" && shell == "bash" && script.len() <= 4096,
            "invalid shell arguments"
        );
        if self.freehand {
            ensure!(
                wrapper == LOGIN || wrapper.strip_prefix("unset FREEHAND_SESSION; ") == Some(LOGIN),
                "unexpected login wrapper"
            );
        } else {
            let inner = wrapper
                .strip_prefix("unset PI_SESSION_FILE PI_PROVIDER PI_MODEL PI_REASONING_LEVEL; ")
                .or_else(|| wrapper.strip_prefix("unset PI_REASONING_LEVEL; "))
                .unwrap_or(wrapper);
            ensure!(
                inner == NONLOGIN || inner.strip_prefix(OFFLINE) == Some(NONLOGIN),
                "unexpected Pi wrapper"
            );
        }
        Ok(script)
    }

    async fn evaluate(&self, cmd: &Command, capture: &mut Capture) -> Result<ExitStatus> {
        let script = self.invocation(cmd)?.trim();
        if script.starts_with(transcript::LOCATE) {
            ensure!(self.freehand, "transcript unavailable");
            return self.transcript(script, capture).await;
        }
        if script == "env | grep '^PI_'" {
            ensure!(!self.freehand, "no Pi environment");
            capture.output = pi_environment(cmd);
            return Ok(ExitStatus::Code(i32::from(capture.output.is_empty())));
        }
        if script.starts_with("python3 ") {
            capture.output = repeated_text(script)?;
            return Ok(ExitStatus::Code(0));
        }
        if script.is_empty() {
            return Ok(ExitStatus::Code(0));
        }
        for step in script.split(';').map(str::trim) {
            match step.split_once(' ') {
                Some(("printf", r#""$0""#)) => {
                    if self.freehand {
                        capture.output.push_str("bash");
                    } else if !self.controlled_shell {
                        // The Linux fixture uses its system shell unless the
                        // paired launcher installs a private Bash alias.
                        capture.output.push_str("/bin/bash");
                    } else {
                        let base = self
                            .cwd
                            .ancestors()
                            .find(|p| p.ends_with("workspace"))
                            .and_then(|p| p.parent())
                            .and_then(|p| p.parent())
                            .context("missing controlled shell root")?;
                        capture
                            .output
                            .push_str(&base.join("tmp/bin/bash").to_string_lossy());
                    }
                }
                Some(("printf", r#""$FREEHAND_SESSION""#)) if self.freehand => {
                    if cmd.args[1] == LOGIN
                        && let Some(session) = cmd.env.get("FREEHAND_SESSION")
                    {
                        ensure!(
                            self.private.as_os_str() == std::ffi::OsStr::new(session),
                            "wrong shell session"
                        );
                        capture.output.push_str(session);
                    }
                }
                Some(("printf", text))
                    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric()) =>
                {
                    capture.output.push_str(text);
                }
                Some(("sleep", seconds)) => {
                    let sleep = Duration::from_secs(seconds.parse::<u16>()?.into());
                    capture.elapsed += sleep;
                    if let Some(timeout) = cmd.timeout
                        && capture.elapsed >= timeout
                    {
                        capture.elapsed = timeout;
                        return Ok(ExitStatus::Signal(9));
                    }
                }
                Some(("exit", code)) => return Ok(ExitStatus::Code(code.parse::<u8>()?.into())),
                None if step == "true" => {}
                _ => bail!("unsupported frozen shell syntax"),
            }
        }
        Ok(ExitStatus::Code(0))
    }

    async fn execute(&self, cmd: Command) -> Result<RetainedProcess, ProcessError> {
        let mut capture = Capture::default();
        let result = self.evaluate(&cmd, &mut capture).await;
        ELAPSED.set(ELAPSED.get().saturating_add(capture.elapsed));
        let timed_out = matches!(result, Ok(ExitStatus::Signal(9)));
        let code = match &result {
            Ok(ExitStatus::Code(code)) => Some(*code),
            _ => None,
        };
        self.captures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(json!({
                "command":cmd.args.last(), "stdout":capture.output, "stderr":"",
                "exit_code":code, "timed_out":timed_out, "elapsed_ms":capture.elapsed.as_millis(),
                "error":result.as_ref().err().map(ToString::to_string), "writes":capture.writes,
            }));
        let output = ProcessOutput {
            status: result.map_err(|e| ProcessError::SpawnFailed(e.to_string()))?,
            stdout: capture.output.into_bytes(),
            stderr: Vec::new(),
            completeness: if timed_out {
                OutputCompleteness::Incomplete
            } else {
                OutputCompleteness::Complete
            },
        };
        if let Some(timeout) = cmd.timeout.filter(|_| timed_out) {
            Ok(RetainedProcess::TimedOut { timeout, output })
        } else {
            Ok(RetainedProcess::Finished(output))
        }
    }
}

#[async_trait]
impl ProcessSpawn for Commands {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        match self.execute(command).await? {
            RetainedProcess::Finished(output) => Ok(output),
            RetainedProcess::TimedOut { timeout, .. } => Err(ProcessError::Timeout(timeout)),
        }
    }

    async fn run_cancellable_retaining(
        &self,
        command: Command,
        cancel: &CancelToken,
    ) -> Result<RetainedProcess, ProcessError> {
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        self.execute(command).await
    }
}

// Only the literal print('text'*N) expression from the output-shaping probes.
// Decode double-quoted shell backslashes before Python string escapes.
fn repeated_text(script: &str) -> Result<String> {
    let expr = script
        .strip_prefix("python3 -c \"print('")
        .and_then(|s| s.strip_suffix(")\""))
        .context("unsupported print expression")?;
    let (text, count) = expr
        .split_once("'*")
        .context("expected string multiplication")?;
    let count = count.parse::<usize>()?;
    let text = text.replace(r"\\n", "\n");
    ensure!(
        text.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'\n')
            && !text.is_empty()
            && count <= 65535 / text.len(),
        "unsupported print literal or size"
    );
    Ok(text.repeat(count) + "\n")
}

fn pi_environment(cmd: &Command) -> String {
    let mut vars = cmd.env.clone();
    vars.insert("PI_OFFLINE".into(), "1".into());
    if cmd.args[1].contains(OFFLINE) {
        vars.insert("PI_SKIP_VERSION_CHECK".into(), "1".into());
    }
    if let Some(unset) = cmd.args[1]
        .strip_prefix("unset ")
        .and_then(|s| s.split_once(';'))
    {
        for name in unset.0.split_ascii_whitespace() {
            vars.remove(name);
        }
    }
    // Bash exports in shell variable table order (1,024 FNV-1 buckets).
    let mut entries = vars
        .into_iter()
        .filter(|(name, _)| name.starts_with("PI_"))
        .collect::<Vec<_>>();
    entries.sort_by_key(|(name, _)| {
        name.bytes().fold(2166136261u32, |h, b| {
            h.wrapping_mul(16777619) ^ u32::from(b)
        }) % 1024
    });
    entries
        .into_iter()
        .map(|(name, value)| format!("{name}={value}\n"))
        .collect()
}

#[cfg(test)]
mod tests;
