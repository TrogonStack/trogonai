use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use trogon_workflows::recipe::Node;
use trogon_workflows::runtime::{Request, Runner};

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

impl Runner for Host {
    fn run(&self, request: &Request) -> Result<String> {
        let (profile, model) = self.select(&request.agent, request.model.as_deref())?;
        let mut cmd = Command::new("trogonai-agent");
        cmd.args([
            "ask",
            "--no-save",
            "--no-color",
            "--max-duration=600",
            "--permission-mode=ask",
            "--deny=*",
            "--tools=-shell",
            "--system",
            &profile.system,
            "--model",
            model,
        ]);
        if let Some(effort) = &request.effort {
            cmd.args(["--effort", effort]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start trogonai-agent ask")?;
        let mut stdin = child.stdin.take().context("missing prompt pipe")?;
        let stdout = child.stdout.take().context("missing result pipe")?;
        let mut bytes = Vec::new();
        let result = std::thread::scope(|scope| -> Result<()> {
            let writer = scope.spawn(move || stdin.write_all(request.prompt.as_bytes()));
            stdout.take(1_048_577).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 1_048_576, "agent result exceeds 1 MiB");
            writer
                .join()
                .map_err(|_| anyhow::anyhow!("prompt writer interrupted"))??;
            Ok(())
        });
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        result?;
        ensure!(status.success(), "agent exited with {status}");
        Ok(String::from_utf8(bytes)?)
    }
}
