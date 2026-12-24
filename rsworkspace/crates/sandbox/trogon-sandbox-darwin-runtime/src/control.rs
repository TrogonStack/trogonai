use std::io;
use std::num::NonZeroU16;
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use futures::TryStreamExt;
use reqwest::{Client, RequestBuilder, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_util::io::StreamReader;
use trogon_sandbox_actor_agent as agent;
use trogon_sandbox_contract::*;

use crate::credentials::LeaseCredentials;
use crate::preflight::Backend;

use crate::constants::{CONTROL_TIMEOUT, MAX_FRAME};

#[derive(Clone)]
pub struct GuestControl {
    client: Client,
    base: String,
    capture_gate: std::sync::Arc<tokio::sync::RwLock<()>>,
}

impl GuestControl {
    pub(crate) fn new(port: NonZeroU16, keys: &LeaseCredentials, backend: Backend) -> Result<Self> {
        trogon_std::tls::install_default_crypto_provider();
        let client = Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            // Each lease owns its client. Keep one authenticated reverse stream
            // available between calls, leaving the other slots for concurrent work.
            .pool_max_idle_per_host(match backend {
                Backend::AppleVirtualization => 0,
                Backend::Wasmtime => 1,
            })
            .pool_idle_timeout(Duration::from_secs(10))
            .add_root_certificate(keys.root.clone())
            .identity(keys.client.clone())
            .build()?;
        Ok(Self {
            client,
            base: format!("https://127.0.0.1:{port}"),
            capture_gate: Default::default(),
        })
    }

    pub(crate) async fn quiesce(&self) -> Result<tokio::sync::OwnedRwLockWriteGuard<()>> {
        let guard = self
            .capture_gate
            .clone()
            .try_write_owned()
            .context("guest operation in progress")?;
        let response = self
            .send(
                self.client
                    .post(format!("{}{}", self.base, agent::COLD_DISK_FLUSH_PATH))
                    .timeout(CONTROL_TIMEOUT),
            )
            .await?;
        ensure!(
            response.status() == reqwest::StatusCode::NO_CONTENT,
            "guest did not acknowledge filesystem flush"
        );
        Ok(guard)
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response> {
        let response = request
            .header(agent::WORKER_PROTOCOL_VERSION_HEADER, agent::GUEST_PROTOCOL_VERSION)
            .send()
            .await?
            .error_for_status()?;
        agent::admit_agent_version(
            response
                .headers()
                .get(agent::AGENT_PROTOCOL_VERSION_HEADER)
                .map(|h| h.to_str())
                .transpose()?,
            agent::MIN_SUPPORTED_AGENT_PROTOCOL_VERSION,
        )?;
        Ok(response)
    }

    fn post(&self, path: &str, request: &impl Serialize) -> RequestBuilder {
        self.client.post(format!("{}{path}", self.base)).json(request)
    }

    pub(crate) async fn bind(&self, binding: &agent::BindLeaseRequest) -> Result<()> {
        ensure!(
            binding.entropy_seed.is_none(),
            "cold guest binding cannot acknowledge a restored entropy state"
        );
        let response = self
            .send(self.post(agent::BIND_PATH, binding).timeout(CONTROL_TIMEOUT))
            .await?;
        ensure!(
            response.status() == reqwest::StatusCode::NO_CONTENT,
            "guest did not acknowledge lease binding"
        );
        Ok(())
    }

    async fn call<T: DeserializeOwned>(&self, path: &str, request: &impl Serialize) -> Result<T> {
        let _operation = self.capture_gate.read().await;
        let mut response = self.send(self.post(path, request).timeout(CONTROL_TIMEOUT)).await?;
        let mut body = Vec::new();
        while let Some(data) = response.chunk().await? {
            ensure!(
                data.len() <= MAX_FRAME - body.len(),
                "guest response exceeds frame limit"
            );
            body.extend_from_slice(&data);
        }
        Ok(serde_json::from_slice(&body)?)
    }

    pub(crate) async fn mount_workspace(&self, lease: &LeaseId) -> Result<()> {
        let command = RunCommandRequest {
            lease_id: lease.clone(),
            command: ["/bin/sh", "-ec",
                "test ! -L /workspace && mkdir -p /workspace && /sbin/mount -t virtiofs workspace /workspace && exec /bin/sysctl -w vfs.generic.virtiofs.entry_cache=0"]
                .into_iter().map(str::to_owned).collect(),
            cwd: Some("/".to_owned()),
            env: CommandEnv::default(),
            timeout_seconds: 20,
            stream_output: StreamedOutput::Disabled,
            run_as_user: None,
            output_retention: OutputRetention::default(),
            max_output_bytes: None,
            redact_values: RedactValues::default(),
            launch_key: None,
            require_launch_cancellation: LaunchCancellation::NotRequired,
            execution: CommandExecution::Attached,
        };
        ensure!(
            matches!(self.exec(&command).await?, RunCommandResponse::Completed(result) if result.exit_code == 0),
            "guest failed to configure its live workspace"
        );
        Ok(())
    }

    pub(crate) async fn prepare_workspace(&self, request: &agent::PrepareWorkspace<'_>) -> Result<bool> {
        let result: Result<agent::PreparedWorkspace> = self.call(agent::PREPARE_WORKSPACE_PATH, request).await;
        match result {
            Ok(receipt) => {
                ensure!(
                    receipt.scope == request.scope,
                    "guest returned a different workspace preparation scope"
                );
                Ok(true)
            }
            Err(error)
                if error.downcast_ref::<reqwest::Error>().and_then(reqwest::Error::status)
                    == Some(reqwest::StatusCode::NOT_FOUND) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    pub async fn exec(&self, request: &RunCommandRequest) -> Result<RunCommandResponse> {
        self.exec_with(request, |_| async { Ok(()) }).await
    }

    pub async fn exec_with<F, Fut>(&self, request: &RunCommandRequest, mut output: F) -> Result<RunCommandResponse>
    where
        F: FnMut(agent::ExecFrame) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let _operation = self.capture_gate.read().await;
        let timeout = Duration::from_secs(u64::from(request.timeout_seconds)) + CONTROL_TIMEOUT;
        let response = self.send(self.post(agent::EXEC_PATH, request).timeout(timeout)).await?;
        let mut frames = Frames::new(response);
        let mut result = None;
        while let Some(frame) = frames.next::<agent::ExecFrame>().await? {
            ensure!(result.is_none(), "guest emitted frames after final outcome");
            match frame {
                agent::ExecFrame::Response(value) => result = Some(value),
                other => output(other).await?,
            }
        }
        result.context("guest command ended without an outcome")
    }

    pub async fn exec_detached_stream(
        &self,
        request: &RunCommandRequest,
    ) -> Result<(RunCommandResponse, Option<DetachedCommandStream>)> {
        let operation = self.capture_gate.clone().read_owned().await;
        let timeout = Duration::from_secs(u64::from(request.timeout_seconds)) + CONTROL_TIMEOUT;
        tokio::time::timeout(CONTROL_TIMEOUT, async {
            let response = match self
                .send(self.post(agent::EXEC_DETACHED_STREAM_PATH, request).timeout(timeout))
                .await
            {
                Ok(response) => response,
                Err(error)
                    if error.downcast_ref::<reqwest::Error>().and_then(reqwest::Error::status)
                        == Some(reqwest::StatusCode::NOT_FOUND) =>
                {
                    return Ok((
                        RunCommandResponse::Denied(LeaseError::InvalidSpec {
                            reason: "guest image does not support detached command streaming".into(),
                        }),
                        None,
                    ));
                }
                Err(error) => return Err(error),
            };
            let mut frames = Frames::new(response);
            let Some(agent::ExecFrame::Response(outcome)) = frames.next().await? else {
                bail!("guest detached command did not acknowledge launch");
            };
            let stream = match &outcome {
                RunCommandResponse::Started(started) => Some(DetachedCommandStream {
                    execution_id: started.execution_id.clone(),
                    frames,
                    _operation: operation,
                }),
                _ => {
                    ensure!(
                        frames.next::<agent::ExecFrame>().await?.is_none(),
                        "guest emitted frames after final outcome"
                    );
                    None
                }
            };
            Ok((outcome, stream))
        })
        .await?
    }

    pub async fn file_op(&self, request: &FileOpRequest) -> Result<FileOpResponse> {
        match self.call(agent::FILE_OP_PATH, request).await {
            Err(err)
                if err.downcast_ref::<reqwest::Error>().and_then(reqwest::Error::status)
                    == Some(reqwest::StatusCode::NOT_FOUND) =>
            {
                Ok(FileOpResponse::Unsupported {
                    message: "guest image predates structured file operations".into(),
                })
            }
            response => response,
        }
    }

    pub(crate) async fn declare_application_ports(&self, lease: &LeaseId, ports: &[Port]) -> Result<()> {
        let request = agent::ApplicationPorts {
            lease_id: lease.clone(),
            ports: ports.to_vec(),
        };
        let response = self
            .send(
                self.post(agent::APPLICATION_PORTS_PATH, &request)
                    .timeout(CONTROL_TIMEOUT),
            )
            .await?;
        ensure!(
            response.status() == reqwest::StatusCode::NO_CONTENT,
            "guest did not accept its application ports"
        );
        Ok(())
    }

    pub async fn preview(&self, request: &GuestPreviewRequest) -> Result<PreviewHttpResult> {
        if agent::reserved_application_port(request.port) {
            return Ok(PreviewHttpResult::PortNotExposed);
        }
        if !request.fits() {
            return Ok(PreviewHttpResult::TooLarge);
        }
        let _operation = self.capture_gate.read().await;
        let mut response = self
            .send(
                self.post(agent::APPLICATION_HTTP_PATH, request)
                    .timeout(CONTROL_TIMEOUT),
            )
            .await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > 1024 * 1024 - body.len() {
                return Ok(PreviewHttpResult::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let outcome: PreviewHttpResult = serde_json::from_slice(&body)?;
        if let PreviewHttpResult::Completed(value) = &outcome {
            if value.body.len() > GuestPreviewRequest::MAX_BODY_BYTES
                || !GuestPreviewRequest::headers_fit(&value.headers)
            {
                return Ok(PreviewHttpResult::TooLarge);
            }
            ensure!(
                (200..=599).contains(&value.status),
                "guest returned an invalid HTTP status"
            );
        }
        Ok(outcome)
    }

    pub async fn read_file(&self, request: &ReadFileRequest) -> Result<ReadFileResponse> {
        self.call(agent::FILES_READ_PATH, request).await
    }

    pub async fn write_files(&self, request: &WriteFilesRequest) -> Result<WriteFilesResponse> {
        self.call(agent::FILES_WRITE_PATH, request).await
    }

    pub async fn poll(&self, request: &PollCommandRequest) -> Result<PollCommandResponse> {
        self.call(agent::EXEC_POLL_PATH, request).await
    }

    pub async fn kill(&self, request: &KillCommandRequest) -> Result<KillCommandResponse> {
        self.call(agent::EXEC_KILL_PATH, request).await
    }

    pub async fn write_stdin(&self, request: &WriteStdinRequest) -> Result<WriteStdinResponse> {
        self.call(agent::EXEC_WRITE_STDIN_PATH, request).await
    }

    pub async fn terminal_op(&self, request: &TerminalRequest) -> Result<TerminalResponse> {
        self.call(agent::TERMINAL_OP_PATH, request).await
    }

    pub async fn terminal_open(&self, request: &TerminalRequest) -> Result<(TerminalResponse, Option<TerminalStream>)> {
        let _operation = self.capture_gate.read().await;
        tokio::time::timeout(CONTROL_TIMEOUT, async {
            let mut stream = TerminalStream(Frames::new(
                self.send(self.post(agent::TERMINAL_OPEN_PATH, request)).await?,
            ));
            match stream.next_frame().await? {
                Some(agent::TerminalFrame::Response(opened @ TerminalResponse::Opened { .. })) => {
                    Ok((opened, Some(stream)))
                }
                Some(agent::TerminalFrame::Response(other)) => Ok((other, None)),
                _ => bail!("guest terminal did not acknowledge open"),
            }
        })
        .await?
    }
}

struct Frames(Pin<Box<dyn AsyncBufRead + Send>>);

impl Frames {
    fn new(response: Response) -> Self {
        let input = response.bytes_stream().map_err(io::Error::other);
        Self(Box::pin(BufReader::new(StreamReader::new(input))))
    }

    async fn next<T: DeserializeOwned>(&mut self) -> Result<Option<T>> {
        let mut line = Vec::new();
        self.0
            .as_mut()
            .take(MAX_FRAME as u64 + 1)
            .read_until(b'\n', &mut line)
            .await?;
        if line.is_empty() {
            return Ok(None);
        }
        ensure!(
            line.len() <= MAX_FRAME && line.last() == Some(&b'\n'),
            "invalid guest frame length or delimiter"
        );
        Ok(Some(serde_json::from_slice(&line)?))
    }
}

pub struct DetachedCommandStream {
    execution_id: ExecutionId,
    frames: Frames,
    _operation: tokio::sync::OwnedRwLockReadGuard<()>,
}

impl DetachedCommandStream {
    pub async fn follow<F, Fut>(mut self, mut output: F) -> Result<CommandOutput>
    where
        F: FnMut(CommandOutputChunk) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let (mut stdout, mut stderr) = (0_u64, 0_u64);
        while let Some(frame) = self.frames.next::<agent::ExecFrame>().await? {
            match frame {
                agent::ExecFrame::Chunk(chunk) => {
                    ensure!(
                        chunk.execution_id == self.execution_id,
                        "guest emitted output for another execution"
                    );
                    let next = match chunk.stream {
                        OutputStream::Stdout => &mut stdout,
                        OutputStream::Stderr => &mut stderr,
                    };
                    ensure!(chunk.seq == *next, "guest emitted out-of-order command output");
                    *next = next
                        .checked_add(1)
                        .context("guest command output sequence overflowed")?;
                    output(chunk).await?;
                }
                agent::ExecFrame::Response(RunCommandResponse::Completed(result)) => {
                    ensure!(
                        self.frames.next::<agent::ExecFrame>().await?.is_none(),
                        "guest emitted frames after detached command completion"
                    );
                    return Ok(result);
                }
                _ => bail!("guest emitted an invalid detached command frame"),
            }
        }
        bail!("guest detached command stream ended without completion")
    }
}

pub struct TerminalStream(Frames);

impl TerminalStream {
    pub async fn next_frame(&mut self) -> Result<Option<agent::TerminalFrame>> {
        self.0.next().await
    }
}
