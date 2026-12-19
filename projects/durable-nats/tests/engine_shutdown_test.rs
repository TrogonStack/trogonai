//! Process-level shutdown coverage for the combined NATS + Connect-RPC
//! engine. The broker is a repository-owned testcontainer, and every signal
//! goes to the child process spawned by the test.

#![cfg(unix)]

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use trogon_nats::test_support::RestartableTestServer;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const EXIT_TIMEOUT: Duration = Duration::from_secs(20);

struct EngineProcess {
    child: Child,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
}

impl EngineProcess {
    async fn start(nats_url: &str) -> anyhow::Result<Self> {
        let http_addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
            .args([
                "connect-serve",
                "--nats-url",
                nats_url,
                "--http-addr",
                &http_addr.to_string(),
                "--partitions",
                "1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("engine stdout was not piped"))?;
        let mut engine = Self {
            child,
            stdout: BufReader::new(stdout).lines(),
        };
        engine.wait_until_started().await?;
        Ok(engine)
    }

    async fn wait_until_started(&mut self) -> anyhow::Result<()> {
        tokio::time::timeout(STARTUP_TIMEOUT, async {
            while let Some(line) = self.stdout.next_line().await? {
                if line.contains("Server started.") {
                    return Ok(());
                }
            }
            let status = self.child.try_wait()?;
            anyhow::bail!("engine exited before startup completed: {status:?}")
        })
        .await
        .map_err(|_| {
            anyhow::anyhow!("engine did not report readiness within {STARTUP_TIMEOUT:?}")
        })?
    }

    async fn terminate_and_wait(&mut self) -> anyhow::Result<std::process::ExitStatus> {
        let pid = self
            .child
            .id()
            .ok_or_else(|| anyhow::anyhow!("engine exited before SIGTERM"))?;
        let status = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()?;
        anyhow::ensure!(
            status.success(),
            "failed to send SIGTERM to engine pid {pid}"
        );

        tokio::time::timeout(EXIT_TIMEOUT, self.child.wait())
            .await
            .map_err(|_| anyhow::anyhow!("engine did not exit within {EXIT_TIMEOUT:?} of SIGTERM"))?
            .map_err(Into::into)
    }
}

impl Drop for EngineProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn connect_serve_exits_gracefully_while_nats_is_running() -> anyhow::Result<()> {
    let server = RestartableTestServer::start_with_jetstream().await;
    let nats_url = format!("nats://{}", server.address());
    let mut engine = EngineProcess::start(&nats_url).await?;

    let status = engine.terminate_and_wait().await?;

    assert!(status.success(), "engine exited with {status}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn connect_serve_exits_after_sigterm_when_nats_is_gone() -> anyhow::Result<()> {
    let server = RestartableTestServer::start_with_jetstream().await;
    let nats_url = format!("nats://{}", server.address());
    let mut engine = EngineProcess::start(&nats_url).await?;
    server.stop().await;

    let status = engine.terminate_and_wait().await?;

    assert!(status.success(), "engine exited with {status}");
    Ok(())
}
