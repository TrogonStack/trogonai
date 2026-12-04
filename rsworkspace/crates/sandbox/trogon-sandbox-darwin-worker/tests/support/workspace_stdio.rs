use std::net::SocketAddr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::Client;
use futures::StreamExt;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use trogon_sandbox_client::{CommandOptions, SandboxClient};
use trogon_sandbox_contract::{
    CommandDeadline, CommandExitMarker, CommandOutputChunk, LeaseId, OutputStream, StdinChunk, StdinEof, StdinMode,
    StdinSeq, StreamedOutput, WriteStdinResponse,
};
use trogon_sandbox_protocol::subjects;

pub struct Cli<'a> {
    pub module: &'a Path,
    pub gateway: SocketAddr,
    pub api_key: &'a str,
}

impl Cli<'_> {
    pub async fn run(&self, lease: &LeaseId) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(70), self.check(lease))
            .await
            .context("sandbox CLI did not finish the stdio bridge")?
    }

    async fn check(&self, lease: &LeaseId) -> Result<()> {
        let cli_config = tempfile::tempdir()?;
        let mut child = Command::new("node")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("SANDBOX_CLI_CONFIG_HOME", cli_config.path())
            .env("SANDBOX_API_KEY", self.api_key)
            .args(["--input-type=module", "--eval"])
            .arg(
                "import { pathToFileURL } from 'node:url';\n\
                 const [path, ...args] = process.argv.slice(1);\n\
                 const { runCli } = await import(pathToFileURL(path).href);\n\
                 process.exitCode = await runCli([process.execPath, path, '--api-key', process.env.SANDBOX_API_KEY, ...args]);",
            )
            .arg("--")
            .arg(self.module)
            .arg("--gateway-http")
            .arg(format!("http://{}", self.gateway))
            .arg("--gateway-ws")
            .arg(format!("ws://{}", self.gateway))
            .args(["exec", lease.as_str(), "--stdio", "--timeout", "60", "--cwd", "/workspace", "--"])
            .args(["/bin/sh", "-c", "printf 'out\n'; printf 'err\n' >&2; /bin/cat; exit 7"])
            .spawn()
            .context("start the sandbox CLI stdio bridge")?;
        let mut stdin = child.stdin.take().context("missing CLI stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().context("missing CLI stdout")?);
        let mut stderr = BufReader::new(child.stderr.take().context("missing CLI stderr")?);
        let mut output = Vec::new();
        let mut diagnostic = Vec::new();
        tokio::try_join!(
            stdout.read_until(b'\n', &mut output),
            stderr.read_until(b'\n', &mut diagnostic)
        )?;
        ensure!(
            output == b"out\n" && diagnostic == b"err\n",
            "CLI did not keep live output streams separate"
        );
        stdin.write_all(b"through the CLI\n").await?;
        stdin.shutdown().await?;
        drop(stdin);
        let (_, _, exit) = tokio::try_join!(
            stdout.read_to_end(&mut output),
            stderr.read_to_end(&mut diagnostic),
            child.wait(),
        )?;
        ensure!(
            output == b"out\nthrough the CLI\n" && diagnostic == b"err\n" && exit.code() == Some(7),
            "sandbox CLI did not preserve input, EOF, output and guest exit",
        );
        Ok(())
    }
}

pub(super) async fn run(sdk: &SandboxClient, client: &Client, lease: &LeaseId) -> Result<()> {
    let mut events = sdk.evidence_stream(lease).await?;
    client.flush().await?;
    let execution = sdk
        .run_command_detached(
            lease,
            [
                "/bin/sh",
                "-c",
                "printf 'ready\n'; printf 'separate\n' >&2; /bin/cat; exit 7",
            ]
            .map(str::to_owned)
            .into(),
            CommandOptions {
                cwd: Some("/workspace".to_owned()),
                timeout_seconds: 60,
                stream_output: StreamedOutput::Enabled,
                ..Default::default()
            },
            StdinMode::Interactive,
            CommandDeadline::Timeout,
        )
        .await
        .context("start interactive Darwin command")?;
    let output_subject = subjects::evidence_command_suffix(&execution);
    let exit_subject = subjects::evidence_command_exit_suffix(&execution);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut input_sent = false;

    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let event = events.next().await.context("evidence stream ended")??;
            if event.subject_suffix == exit_subject {
                let exit: CommandExitMarker = serde_json::from_slice(&event.payload)?;
                ensure!(
                    exit.execution_id == execution && exit.exit_code == Some(7),
                    "unexpected command exit marker"
                );
                break;
            }
            if event.subject_suffix != output_subject {
                continue;
            }
            let chunk: CommandOutputChunk = serde_json::from_slice(&event.payload)?;
            ensure!(
                chunk.execution_id == execution,
                "evidence execution ID differs from grant"
            );
            match chunk.stream {
                OutputStream::Stdout => stdout.extend(chunk.data),
                OutputStream::Stderr => stderr.extend(chunk.data),
            }
            if !input_sent && stdout == b"ready\n" && stderr == b"separate\n" {
                let ack = sdk
                    .write_stdin(
                        lease,
                        &execution,
                        StdinSeq::new(0),
                        StdinChunk::new(b"host input\n".to_vec())?,
                        StdinEof::Close,
                    )
                    .await?;
                ensure!(
                    ack == WriteStdinResponse::Written {
                        next_seq: StdinSeq::new(1)
                    },
                    "guest did not accept input and EOF"
                );
                input_sent = true;
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("timed out waiting for separate live output and command exit")??;
    ensure!(
        input_sent && stdout == b"ready\nhost input\n" && stderr == b"separate\n",
        "guest stdio transcript differs"
    );
    Ok(())
}
