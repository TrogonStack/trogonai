use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use super::{Observation, Poll};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Input<'a> {
    config: Value,
    cursor: Option<&'a Value>,
    workspace_path: &'a Path,
    additional_directories: [String; 0],
}

pub(super) async fn observe(argv: &[String], workspace: &Path, poll: &Poll) -> Result<Observation> {
    let mut config = poll.config.clone();
    config.as_object_mut().context("invalid config")?.remove("command");
    let input = serde_json::to_vec(&Input {
        config,
        cursor: poll.cursor.as_ref(),
        workspace_path: workspace,
        additional_directories: [],
    })?;
    let (binary, args) = argv.split_first().context("missing command")?;
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .env_clear()
        .current_dir(workspace)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    #[cfg(unix)]
    let group = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .map(nix::unistd::Pid::from_raw);
    let mut stdin = child.stdin.take().context("missing stdin")?;
    let mut stdout = child.stdout.take().context("missing stdout")?.take(1_048_577);
    let timeout = Duration::from_secs(poll.config["commandTimeoutSec"].as_u64().unwrap_or(60).min(600));
    let result = tokio::time::timeout(timeout, async {
        let mut bytes = Vec::new();
        let write = async move { stdin.write_all(&input).await };
        tokio::try_join!(write, stdout.read_to_end(&mut bytes))?;
        ensure!(bytes.len() <= 1_048_576, "watch result exceeds 1 MiB");
        ensure!(child.wait().await?.success(), "watch command failed");
        Ok::<Observation, anyhow::Error>(serde_json::from_slice(&bytes)?)
    })
    .await;
    if !matches!(result, Ok(Ok(_))) {
        #[cfg(unix)]
        if let Some(group) = group {
            let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        }
        if child.id().is_some() {
            let _ = child.kill().await;
        }
    }
    result.context("watch timeout")?
}
