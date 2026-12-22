use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;
use trogon_sandbox_protocol::DispatchSigner;

const MAX_HTTP_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct Allocation {
    pub creates: usize,
    pub container: Option<String>,
    pub started: bool,
    baseline_exec: Option<String>,
    pub baseline_complete: bool,
    pub fault_injected: bool,
}

struct Control {
    owner: String,
    fault_lease: String,
    allocations: HashMap<String, Allocation>,
    /// Why each proxied connection failed, with its request line when it was read.
    failed_connections: Vec<String>,
}

pub struct Proxy {
    _directory: tempfile::TempDir,
    socket: PathBuf,
    control: Arc<Mutex<Control>>,
    cancel: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Proxy {
    pub async fn start(owner: &str, control_lease: &str, fault_lease: &str) -> anyhow::Result<Self> {
        let upstream = trogon_std::env::ReadEnv::var(&trogon_std::env::SystemEnv, "DOCKER_HOST")
            .unwrap_or_else(|_| "unix:///var/run/docker.sock".into());
        let upstream = PathBuf::from(
            upstream
                .strip_prefix("unix://")
                .context("this actual Docker API fault fixture requires a Unix Docker endpoint")?,
        );
        drop(tokio::time::timeout(Duration::from_secs(5), UnixStream::connect(&upstream)).await??);
        Self::start_with_upstream(owner, control_lease, fault_lease, upstream).await
    }

    /// Starts the proxy against an explicit upstream socket. The caller owns the upstream's lifecycle.
    pub async fn start_with_upstream(
        owner: &str,
        control_lease: &str,
        fault_lease: &str,
        upstream: PathBuf,
    ) -> anyhow::Result<Self> {
        let directory = tempfile::Builder::new().prefix("docker-fault-").tempdir_in("/tmp")?;
        let socket = directory.path().join("api.sock");
        let listener = UnixListener::bind(&socket)?;
        let control = Arc::new(Mutex::new(Control {
            owner: owner.into(),
            fault_lease: fault_lease.into(),
            allocations: HashMap::from([
                (control_lease.into(), Allocation::default()),
                (fault_lease.into(), Allocation::default()),
            ]),
            failed_connections: Vec::new(),
        }));
        let cancel = CancellationToken::new();
        let task = tokio::spawn({
            let (control, cancel) = (control.clone(), cancel.clone());
            async move {
                let mut connections = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { break; };
                            let (upstream, control, cancel) = (upstream.clone(), control.clone(), cancel.clone());
                            connections.spawn(async move {
                                tokio::select! {
                                    _ = cancel.cancelled() => {}
                                    result = serve(stream, &upstream, &control) => {
                                        if let Err(error) = result {
                                            control.lock().unwrap_or_else(std::sync::PoisonError::into_inner).failed_connections.push(format!("{error:#}"));
                                        }
                                    }
                                }
                            });
                        }
                        _ = connections.join_next(), if !connections.is_empty() => {}
                    }
                }
                connections.abort_all();
                while connections.join_next().await.is_some() {}
            }
        });
        Ok(Self {
            _directory: directory,
            socket,
            control,
            cancel,
            task: Some(task),
        })
    }

    pub fn docker_host(&self) -> String {
        format!("unix://{}", self.socket.display())
    }

    pub fn allocation(&self, lease: &str) -> Allocation {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .allocations
            .get(lease)
            .cloned()
            .unwrap_or_default()
    }

    pub fn failed_connections(&self) -> Vec<String> {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failed_connections
            .clone()
    }

    pub async fn stop(&mut self) -> anyhow::Result<()> {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            tokio::time::timeout(Duration::from_secs(5), task).await??;
        }
        Ok(())
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

struct Request {
    method: String,
    path: String,
    header: String,
    body: Vec<u8>,
    upgraded: bool,
}

async fn request(stream: &mut UnixStream) -> anyhow::Result<Request> {
    let mut bytes = Vec::new();
    let header_end = loop {
        if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
        ensure!(bytes.len() < 65536, "Docker proxy request header exceeded its bound");
        let mut buffer = [0; 4096];
        let count = stream.read(&mut buffer).await?;
        ensure!(count > 0, "Docker proxy request closed before its header");
        bytes.extend_from_slice(&buffer[..count]);
    };
    let header = std::str::from_utf8(&bytes[..header_end])?.to_owned();
    let mut first = header
        .lines()
        .next()
        .context("Docker proxy request line absent")?
        .split_whitespace();
    let method = first.next().context("Docker proxy method absent")?.to_owned();
    let path = first
        .next()
        .context("Docker proxy path absent")?
        .split('?')
        .next()
        .unwrap_or_default()
        .to_owned();
    let mut length = 0;
    let mut upgraded = false;
    for line in header.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>()?;
            }
            if name.eq_ignore_ascii_case("upgrade") {
                upgraded = true;
            }
            ensure!(
                !name.eq_ignore_ascii_case("transfer-encoding"),
                "Docker proxy fixture requires bounded nonchunked requests"
            );
        }
    }
    ensure!(length <= MAX_HTTP_BYTES, "Docker proxy request body exceeded its bound");
    while bytes.len() < header_end + length {
        let mut buffer = [0; 4096];
        let count = stream.read(&mut buffer).await?;
        ensure!(count > 0, "Docker proxy request body closed early");
        bytes.extend_from_slice(&buffer[..count]);
    }
    ensure!(
        bytes.len() == header_end + length,
        "Docker proxy received pipelined request bytes"
    );
    Ok(Request {
        method,
        path,
        header,
        body: bytes[header_end..].to_vec(),
        upgraded,
    })
}

fn endpoint(path: &str) -> &str {
    let Some((version, rest)) = path.strip_prefix('/').and_then(|path| path.split_once('/')) else {
        return path;
    };
    if version
        .strip_prefix('v')
        .is_some_and(|version| !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.'))
    {
        &path[path.len() - rest.len() - 1..]
    } else {
        path
    }
}

fn response_json(bytes: &[u8]) -> anyhow::Result<(u16, Value)> {
    let end = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .context("Docker proxy response header absent")?
        + 4;
    let header = std::str::from_utf8(&bytes[..end])?;
    let status = header
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .context("Docker proxy response status absent")?
        .parse()?;
    let mut body = bytes[end..].to_vec();
    if header.lines().any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.eq_ignore_ascii_case("transfer-encoding") && value.trim().eq_ignore_ascii_case("chunked")
        })
    }) {
        let mut decoded = Vec::new();
        let mut rest = body.as_slice();
        loop {
            let line_end = rest
                .windows(2)
                .position(|window| window == b"\r\n")
                .context("Docker proxy chunk header absent")?;
            let length = usize::from_str_radix(
                std::str::from_utf8(&rest[..line_end])?
                    .split(';')
                    .next()
                    .unwrap_or_default(),
                16,
            )?;
            rest = &rest[line_end + 2..];
            if length == 0 {
                break;
            }
            ensure!(
                length <= rest.len().saturating_sub(2) && &rest[length..length + 2] == b"\r\n",
                "Docker proxy chunk body invalid"
            );
            decoded.extend_from_slice(&rest[..length]);
            rest = &rest[length + 2..];
        }
        body = decoded;
    }
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)?
    };
    Ok((status, value))
}

fn observe(request: &Request, bytes: &[u8], control: &mut Control) -> anyhow::Result<()> {
    let path = endpoint(&request.path);
    if !matches!(request.method.as_str(), "GET" | "POST") {
        return Ok(());
    }
    let interesting = path == "/containers/create"
        || path.ends_with("/exec")
        || path.ends_with("/start")
        || path.starts_with("/exec/") && path.ends_with("/json");
    if !interesting {
        return Ok(());
    }
    let (status, response) = response_json(bytes)?;
    if !(200..300).contains(&status) {
        return Ok(());
    }
    if request.method == "POST" && path == "/containers/create" {
        let body: Value = serde_json::from_slice(&request.body)?;
        if body
            .pointer("/Labels/sandbox.trogon.live~1owner")
            .and_then(Value::as_str)
            != Some(control.owner.as_str())
        {
            return Ok(());
        }
        if body
            .pointer("/Labels/sandbox.trogon.live~1role")
            .and_then(Value::as_str)
            == Some("checkpoint-probe")
        {
            // The worker's startup capability probe is owned but is not a lease allocation.
            return Ok(());
        }
        let lease = body
            .pointer("/Labels/sandbox.trogon.live~1lease-id")
            .and_then(Value::as_str)
            .context("actual owned Docker create omitted lease label")?;
        let entry = control
            .allocations
            .get_mut(lease)
            .context("actual Docker create used an unregistered owned lease")?;
        let id = response
            .get("Id")
            .and_then(Value::as_str)
            .context("actual Docker create response omitted its canonical ID")?;
        ensure!(
            id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "actual Docker create ID was not canonical"
        );
        entry.creates += 1;
        entry.container = Some(id.into());
        return Ok(());
    }
    for entry in control.allocations.values_mut() {
        let Some(id) = &entry.container else {
            continue;
        };
        if request.method == "POST" && path == format!("/containers/{id}/start") {
            entry.started = true;
        }
        if request.method == "POST" && path == format!("/containers/{id}/exec") {
            let body: Value = serde_json::from_slice(&request.body)?;
            if body
                .get("Cmd")
                .and_then(Value::as_array)
                .is_some_and(|command| command.get(4).and_then(Value::as_str) == Some("/workspace"))
            {
                entry.baseline_exec = Some(
                    response
                        .get("Id")
                        .and_then(Value::as_str)
                        .context("actual baseline exec response omitted identity")?
                        .into(),
                );
            }
        }
        if request.method == "GET"
            && entry
                .baseline_exec
                .as_ref()
                .is_some_and(|exec| path == format!("/exec/{exec}/json"))
        {
            ensure!(
                response.get("ID").and_then(Value::as_str) == entry.baseline_exec.as_deref(),
                "baseline exec inspection changed identity"
            );
            entry.baseline_complete = response.get("Running").and_then(Value::as_bool) == Some(false);
        }
    }
    Ok(())
}

/// Relays one request to the engine. It sets no deadline of its own: the worker's request timeouts bound each call, and
/// a busy engine took longer than the fixed 20 s this relay once allowed (a `GET /info` under load). [`Proxy::stop`]
/// ends whatever is still in flight.
async fn serve(mut downstream: UnixStream, upstream_path: &Path, control: &Arc<Mutex<Control>>) -> anyhow::Result<()> {
    let request = request(&mut downstream).await?;
    forward(downstream, &request, upstream_path, control)
        .await
        .with_context(|| format!("{} {}", request.method, endpoint(&request.path)))
}

async fn forward(
    mut downstream: UnixStream,
    request: &Request,
    upstream_path: &Path,
    control: &Arc<Mutex<Control>>,
) -> anyhow::Result<()> {
    let inject = {
        let mut control = control.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let fault_lease = control.fault_lease.clone();
        let allocation = control
            .allocations
            .get_mut(&fault_lease)
            .context("fault allocation missing")?;
        if request.method == "GET"
            && allocation.started
            && allocation.baseline_complete
            && !allocation.fault_injected
            && allocation
                .container
                .as_ref()
                .is_some_and(|id| endpoint(&request.path) == format!("/containers/{id}/json"))
        {
            allocation.fault_injected = true;
            true
        } else {
            false
        }
    };
    if inject {
        let body = br#"{"message":"owned post-allocation inspect fault"}"#;
        downstream.write_all(format!("HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await?;
        downstream.write_all(body).await?;
        downstream.shutdown().await?;
        return Ok(());
    }
    let mut upstream = UnixStream::connect(upstream_path).await?;
    let mut header = request.header.clone();
    if !request.upgraded {
        header = request
            .header
            .lines()
            .filter(|line| {
                !line
                    .split_once(':')
                    .is_some_and(|(name, _)| name.eq_ignore_ascii_case("connection"))
            })
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\r\n");
        header.push_str("\r\nConnection: close\r\n\r\n");
    }
    let write_error = match upstream.write_all(header.as_bytes()).await {
        Ok(()) => upstream.write_all(&request.body).await.err(),
        Err(error) => Some(error),
    };
    if request.upgraded {
        if let Some(error) = write_error {
            return Err(error.into());
        }
        tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await?;
    } else {
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 8192];
        let mut read_error = None;
        loop {
            match upstream.read(&mut buffer).await {
                Ok(0) => break,
                Ok(count) => {
                    ensure!(
                        bytes.len() + count <= MAX_HTTP_BYTES,
                        "Docker proxy response exceeded its bound"
                    );
                    bytes.extend_from_slice(&buffer[..count]);
                }
                Err(error) => {
                    read_error = Some(error);
                    break;
                }
            }
        }
        let clean_eof = read_error.is_none();
        if let Some(error) = write_error.or(read_error) {
            ensure!(
                complete_response(&bytes, clean_eof),
                "Docker proxy upstream closed before a complete response: {error}"
            );
        }
        observe(
            request,
            &bytes,
            &mut control.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        )?;
        downstream.write_all(&bytes).await?;
        downstream.shutdown().await?;
    }
    Ok(())
}

/// Whether `bytes` holds a complete final HTTP/1 response. Used only when a request write or response read failed:
/// an engine that rejects a route may answer and close before reading the request body, so the reply is still
/// the engine's answer; anything short of a complete final response remains a transport failure.
fn complete_response(bytes: &[u8], clean_eof: bool) -> bool {
    let Some(header_end) = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
    else {
        return false;
    };
    let Ok(header) = std::str::from_utf8(&bytes[..header_end]) else {
        return false;
    };
    let mut lines = header.lines();
    let Some(status_line) = lines.next() else {
        return false;
    };
    let mut parts = status_line.split_whitespace();
    let Some(version) = parts.next() else {
        return false;
    };
    if !version.starts_with("HTTP/1.") {
        return false;
    }
    let Some(status) = parts.next().and_then(|value| value.parse::<u16>().ok()) else {
        return false;
    };
    // Interim responses (100, 103, ...) and protocol switches are not a final reply for this non-upgraded relay.
    if !(200..=999).contains(&status) {
        return false;
    }
    let mut content_length = None;
    let mut chunked = false;
    let mut transfer_encoding = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(length) = value.trim().parse::<usize>() else {
                return false;
            };
            if content_length.replace(length).is_some() {
                return false;
            }
        }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            if transfer_encoding {
                return false;
            }
            transfer_encoding = true;
            let codings: Vec<_> = value
                .split(',')
                .map(str::trim)
                .filter(|coding| !coding.is_empty())
                .collect();
            if codings.len() == 1 && codings[0].eq_ignore_ascii_case("chunked") {
                chunked = true;
            } else {
                return false;
            }
        }
    }
    if chunked && content_length.is_some() {
        return false;
    }
    let body = &bytes[header_end..];
    if chunked {
        let mut rest = body;
        loop {
            let Some(line_end) = rest.windows(2).position(|window| window == b"\r\n") else {
                return false;
            };
            let Ok(line) = std::str::from_utf8(&rest[..line_end]) else {
                return false;
            };
            let Ok(length) = usize::from_str_radix(line.split(';').next().unwrap_or_default().trim(), 16) else {
                return false;
            };
            rest = &rest[line_end + 2..];
            if length == 0 {
                loop {
                    let Some(trailer_end) = rest.windows(2).position(|window| window == b"\r\n") else {
                        return false;
                    };
                    rest = &rest[trailer_end + 2..];
                    if trailer_end == 0 {
                        return rest.is_empty();
                    }
                }
            }
            if length > rest.len().saturating_sub(2) || &rest[length..length + 2] != b"\r\n" {
                return false;
            }
            rest = &rest[length + 2..];
        }
    }
    if matches!(status, 204 | 304) {
        return body.is_empty() && (status == 304 || content_length.is_none());
    }
    match content_length {
        Some(length) => body.len() == length,
        None => clean_eof,
    }
}

pub struct Worker(Option<Child>);

impl Worker {
    pub fn start(
        nats: &super::targeted_process_support::Nats,
        state: &Path,
        owner: &str,
        signer: &DispatchSigner,
        proxy: Option<&Proxy>,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(state)?;
        std::fs::set_permissions(state, std::fs::Permissions::from_mode(0o700))?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-docker-worker"));
        command.env_clear();
        for name in [
            "PATH",
            "HOME",
            "TMPDIR",
            "DOCKER_HOST",
            "DOCKER_CONTEXT",
            "DOCKER_CONFIG",
            "DOCKER_CERT_PATH",
            "DOCKER_TLS_VERIFY",
            "XDG_RUNTIME_DIR",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            if let Some(value) = trogon_std::env::ReadEnv::var_os(&trogon_std::env::SystemEnv, name) {
                command.env(name, value);
            }
        }
        if let Some(proxy) = proxy {
            command.env("DOCKER_HOST", proxy.docker_host());
        }
        let child = command
            .env("SANDBOX_NATS_URL", &nats.url)
            .env(trogon_sandbox_providers::TEST_LIFELINE_CONTAINER_ENV, nats.lifeline)
            .env("SANDBOX_DOCKER_STATE_DIR", state)
            .env("SANDBOX_DOCKER_WORKER_OWNER", owner)
            .env("SANDBOX_IMAGE", super::targeted_process_support::IMAGE)
            .env("SANDBOX_EGRESS_PROXY_IMAGE", super::targeted_process_support::IMAGE)
            .env("SANDBOX_WARM_POOL_ENABLED", "false")
            .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
            .env("SANDBOX_WORKER_AUTHORITY", "off")
            .env("SANDBOX_DISPATCH_VERIFY", "require")
            .env("SANDBOX_FENCE_EPOCH", "require")
            .env("SANDBOX_DISPATCH_FENCE_FILE", state.join("dispatch-fence.jsonl"))
            .env(
                "SANDBOX_DISPATCH_PUBLIC_KEYS",
                format!("{}:{}", signer.key_id(), signer.public_key_b64()),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("actual inspect-fault worker could not start")?;
        Ok(Self(Some(child)))
    }

    pub fn alive(&mut self) -> anyhow::Result<bool> {
        Ok(self.0.as_mut().context("owned worker stopped")?.try_wait()?.is_none())
    }

    pub fn stop(&mut self) -> anyhow::Result<()> {
        if let Some(mut child) = self.0.take() {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod response_framing_tests {
    use super::complete_response;

    const COMPLETE_404: &[u8] =
        b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 10\r\nConnection: close\r\n\r\nNot Found\n";

    #[test]
    fn accepts_a_complete_final_content_length_reply() {
        assert!(complete_response(COMPLETE_404, false));
        assert!(complete_response(COMPLETE_404, true));
    }

    #[test]
    fn accepts_a_complete_chunked_reply_without_trailing_bytes() {
        let reply = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert!(complete_response(reply, false));
    }

    #[test]
    fn rejects_interim_only_replies() {
        for status in [b"100 Continue".as_slice(), b"103 Early Hints".as_slice()] {
            let mut reply = b"HTTP/1.1 ".to_vec();
            reply.extend_from_slice(status);
            reply.extend_from_slice(b"\r\n\r\n");
            assert!(!complete_response(&reply, true), "{status:?}");
        }
    }

    #[test]
    fn rejects_truncated_or_trailing_content_length_replies() {
        let truncated = b"HTTP/1.1 404 Not Found\r\nContent-Length: 10\r\n\r\nNot";
        assert!(!complete_response(truncated, true));
        let mut trailing = COMPLETE_404.to_vec();
        trailing.extend_from_slice(b"extra");
        assert!(!complete_response(&trailing, true));
    }

    #[test]
    fn rejects_truncated_chunked_replies_and_trailing_bytes() {
        let truncated = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel";
        assert!(!complete_response(truncated, true));
        let missing_terminator = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n";
        assert!(!complete_response(missing_terminator, true));
        let trailing = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\nextra";
        assert!(!complete_response(trailing, true));
    }

    #[test]
    fn rejects_conflicting_length_and_transfer_encoding() {
        let conflicting =
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert!(!complete_response(conflicting, true));
        let unsupported_encoding = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\nhello";
        assert!(!complete_response(unsupported_encoding, true));
    }
}
