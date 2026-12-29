//! Packaged Peer invoke helper and ACP responders for paired Ready handoff tests.

#[path = "../../../../../../../../../teams/trogon-team-rpc/src/console/tests/handoff_tests/agent/model.rs"]
mod model;

#[path = "../../../../../../../../../teams/trogon-team-rpc/src/console/tests/handoff_tests/agent/server.rs"]
mod server;

use std::{process::Stdio, time::Duration};

use anyhow::{Result, anyhow, ensure};
use async_nats::Client;
use tokio::{io::AsyncWriteExt, process::Command, sync::oneshot, time::timeout};

/// Synthetic author assignment used as the first Peer handoff body.
pub(super) async fn assignment_text() -> Result<String> {
    model::assignment_text().await
}

/// Run a packaged Peer with a bounded wait. Returns trimmed stdout only on success.
pub(super) async fn invoke(mut command: Command, input: Option<&str>) -> Result<String> {
    let mut process = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = process.stdin.take().ok_or_else(|| anyhow!("missing peer stdin"))?;
    if let Some(text) = input {
        stdin.write_all(text.as_bytes()).await?;
    }
    drop(stdin);
    let output = match timeout(Duration::from_secs(115), process.wait_with_output()).await {
        Ok(output) => output?,
        Err(_) => return Err(anyhow!("packaged peer command exceeded 115s deadline")),
    };
    ensure!(output.status.success(), "peer command failed: {}", output.status);
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

/// Drive a single worker only after the ACP command consumer is ready.
pub(super) async fn served_turn(
    agent: Client,
    namespace: &'static str,
    session: &'static str,
    expected: String,
    worker: impl Future<Output = Result<()>>,
) -> Result<String> {
    served_turn_with_relay(agent, namespace, session, expected, worker, None).await
}

pub(super) async fn served_turn_with_relay(
    agent: Client,
    namespace: &'static str,
    session: &'static str,
    expected: String,
    worker: impl Future<Output = Result<()>>,
    relay: Option<server::Relay>,
) -> Result<String> {
    server::on_local_set(async {
        let mut handler = server::SessionServer::new(session);
        handler.relay = relay;
        handler.expect(expected).await;
        let (ready, started) = oneshot::channel();
        let (stop, shutdown) = oneshot::channel();
        let serving = tokio::task::spawn_local(handler.clone().serve(agent, namespace, ready, shutdown));
        timeout(Duration::from_secs(20), started)
            .await?
            .map_err(|_| anyhow!("ACP server stopped before readiness"))?;
        let result = worker.await;
        let _ = stop.send(());
        timeout(Duration::from_secs(15), serving).await???;
        result?;
        ensure!(
            handler.prompts() == 1 && handler.models() == 1,
            "expected one bound ACP turn"
        );
        handler.last_reply().await
    })
    .await
}

pub(super) async fn session_model(role: &str, prompt: &str) -> Result<String> {
    model::respond(role, prompt).await
}

pub(super) async fn turn(agent: Client, mut worker: Command, caller: &str, expected: String) -> Result<String> {
    let (namespace, native_id) = match caller {
        "remy" => ("checkout_reviewer", "session-remy"),
        "quinn" => ("checkout_lead", "session-quinn"),
        _ => return Err(anyhow!("unsupported peer caller")),
    };
    worker.args(["run", "--acp-prefix", namespace, "--max-turns", "1"]);
    served_turn(agent, namespace, native_id, expected, async {
        ensure!(invoke(worker, None).await?.is_empty(), "peer emitted private output");
        Ok(())
    })
    .await
}
