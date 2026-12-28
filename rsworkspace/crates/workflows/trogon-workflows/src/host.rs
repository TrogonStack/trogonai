use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::process::{Command, Stdio};

use crate::journal::{Dispatch, DispatchError, Start};
use crate::recipe::Node;
use crate::runtime::Request;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    system: String,
    model: String,
    #[serde(default)]
    allowed_models: Vec<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Host(BTreeMap<String, Profile>);

impl Host {
    fn select<'a>(&'a self, agent: &str, model: Option<&'a str>) -> Result<(&'a Profile, &'a str)> {
        let profile = self.0.get(agent).context("unknown workflow agent")?;
        let selected = model.unwrap_or(&profile.model);
        ensure!(
            !profile.system.trim().is_empty()
                && !selected.trim().is_empty()
                && (selected == profile.model || profile.allowed_models.iter().any(|m| m == selected)),
            "unauthorized model or incomplete profile"
        );
        Ok((profile, selected))
    }

    pub fn admit(&self, nodes: &[Node]) -> Result<()> {
        for node in nodes {
            match node {
                Node::Watch(_) | Node::Approval { .. } => {}
                Node::Step(step) => {
                    self.select(&step.agent, step.model_id.as_deref())?;
                }
                Node::Sequence { steps, .. } | Node::Repeat { steps, .. } => self.admit(steps)?,
                Node::Parallel { branches, .. } => self.admit(branches)?,
            }
        }
        Ok(())
    }
}

pub(crate) struct AgentDispatch<'a> {
    host: &'a Host,
    use_local_context: bool,
}

impl<'a> AgentDispatch<'a> {
    pub(crate) fn for_resume(host: &'a Host, use_local_context: bool) -> Self {
        Self {
            host,
            use_local_context,
        }
    }

    pub(crate) fn for_start(host: &'a Host, start: &Start<'_>) -> Self {
        Self {
            host,
            use_local_context: matches!(start, Start::Manual { .. }),
        }
    }
}

impl Dispatch for AgentDispatch<'_> {
    fn dispatch(&self, request: &Request, stdout: File) -> Result<String, DispatchError> {
        let mut cmd = Command::new("trogonai-agent");
        cmd.args(["ask", "--no-save"]);
        self.host
            .configure(&mut cmd, request)
            .map_err(DispatchError::NotStarted)?;
        if !self.use_local_context {
            cmd.args(["--config=context=false", "--no-skills"]);
        }
        launch(cmd, request, stdout)
    }
}

#[derive(Deserialize)]
pub struct SessionResult {
    pub session_id: String,
    pub final_output: String,
}

impl Host {
    /// Run a fresh saved Session with only the tenant's private agent configuration.
    pub fn session(
        &self,
        request: &Request,
        stdout: File,
        home: &std::path::Path,
        binary: &std::path::Path,
    ) -> Result<SessionResult, DispatchError> {
        let mut isolated = Command::new(binary);
        isolated.arg("ask");
        self.configure(&mut isolated, request)
            .map_err(DispatchError::NotStarted)?;
        isolated
            .args(["--json", "--config=context=false", "--no-skills"])
            .env_clear()
            .env("HOME", home)
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_HOME", home.join(".trogonai-agent"))
            .current_dir(home);
        let result = launch(isolated, request, stdout)?;
        let session: SessionResult = serde_json::from_str(&result)
            .context("invalid session receipt")
            .map_err(DispatchError::Uncertain)?;
        if session.session_id.trim().is_empty() {
            return Err(DispatchError::Uncertain(anyhow::anyhow!("session was not saved")));
        }
        Ok(session)
    }

    fn configure(&self, cmd: &mut Command, request: &Request) -> Result<()> {
        let (profile, model) = self.select(&request.agent, request.model.as_deref())?;
        cmd.args([
            "--no-color",
            "--max-duration=600",
            "--permission-mode=ask",
            "--deny=*",
            // Web fetch uses exact domain rules and bypasses wildcard permission matching.
            "--tools=-shell,-web_fetch",
            "--system",
            &profile.system,
            "--model",
            model,
        ]);
        if let Some(effort) = &request.effort {
            cmd.args(["--effort", effort]);
        }
        Ok(())
    }
}

fn launch(mut cmd: Command, request: &Request, stdout: File) -> Result<String, DispatchError> {
    let sink = stdout
        .try_clone()
        .context("clone result file")
        .map_err(DispatchError::NotStarted)?;
    let child = cmd
        .stdin(Stdio::piped())
        .stdout(sink)
        .stderr(Stdio::null())
        .spawn()
        .context("start trogonai-agent ask")
        .map_err(DispatchError::NotStarted)?;
    collect(child, request, stdout).map_err(DispatchError::Uncertain)
}

fn collect(mut child: std::process::Child, request: &Request, mut stdout: File) -> Result<String> {
    let mut stdin = child.stdin.take().context("missing prompt pipe")?;
    let sent = stdin.write_all(request.prompt.as_bytes());
    drop(stdin);
    if sent.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    sent?;
    ensure!(status.success(), "agent exited with {status}");
    stdout.sync_all()?;
    stdout.rewind()?;
    let mut bytes = Vec::new();
    stdout.take(1_048_577).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1_048_576, "agent result exceeds 1 MiB");
    Ok(String::from_utf8(bytes)?)
}
