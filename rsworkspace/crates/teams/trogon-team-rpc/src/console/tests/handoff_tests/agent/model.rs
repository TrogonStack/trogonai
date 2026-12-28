//! An optional local test executable receives a role argument and one synthetic
//! prompt on stdin. Only the test agent uses this adapter. The worker always
//! reaches the bound Session via ACP.
use std::{io::Write, path::PathBuf, process::Stdio, time::Duration};

use anyhow::{Result, anyhow, ensure};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use trogon_peer_context::MAX_MESSAGE_BYTES;
use trogon_std::env::{ReadEnv, SystemEnv};

pub(crate) async fn assignment_text() -> Result<String> {
    respond("author", "Request a review of payment retries after a timeout.").await
}

pub(super) async fn respond(role: &str, prompt: &str) -> Result<String> {
    let Some(program) = SystemEnv.var_os("TROGONAI_TEAM_TEST_AGENT") else {
        if role == "author" {
            return Ok("Review the payment retry after a timeout".into());
        }
        return Ok(format!(
            "Require an idempotency key for payment retry. Review {}",
            uuid::Uuid::new_v4()
        ));
    };
    let program = PathBuf::from(program);
    ensure!(program.is_absolute(), "expected absolute test executable path");
    let mut child = Command::new(program)
        .arg(role)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let run = async {
        let mut input = child.stdin.take().ok_or_else(|| anyhow!("missing agent stdin"))?;
        input.write_all(prompt.as_bytes()).await?;
        drop(input);
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("missing agent stdout"))?
            .take(MAX_MESSAGE_BYTES as u64 + 1);
        let mut text = String::new();
        output.read_to_string(&mut text).await?;
        ensure!(
            text.len() <= MAX_MESSAGE_BYTES && !text.trim().is_empty(),
            "invalid agent response"
        );
        ensure!(child.wait().await?.success(), "local test agent failed");
        writeln!(
            std::io::stderr().lock(),
            "Local test agent {role} completed with {} bytes",
            text.len()
        )?;
        Ok(text.trim_end().to_owned())
    };
    tokio::time::timeout(Duration::from_secs(90), run).await?
}
