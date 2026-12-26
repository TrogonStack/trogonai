//! The fake Docker API the deadline fixtures serve over TCP.

use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

use super::*;

pub(super) struct DockerApi {
    pub(super) endpoint: String,
    pub(super) remote: Arc<RemoteExecution>,
    stop: CancellationToken,
    task: Option<JoinHandle<Result<(), FixtureError>>>,
}

impl Drop for DockerApi {
    fn drop(&mut self) {
        self.remote.release.cancel();
        self.remote.allow_signal_start.cancel();
        self.remote.end_inspections.cancel();
        self.stop.cancel();
    }
}

impl DockerApi {
    pub(super) async fn start(signal_reply: SignalReply) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let remote = Arc::new(RemoteExecution {
            probe_passes: AtomicBool::new(false),
            running: AtomicBool::new(false),
            started: Notify::new(),
            hold_start: AtomicBool::new(false),
            start_entered: Notify::new(),
            allow_start: CancellationToken::new(),
            hold_signal_start: AtomicBool::new(false),
            signal_start_entered: Notify::new(),
            allow_signal_start: CancellationToken::new(),
            marked_descendant: AtomicBool::new(false),
            release: CancellationToken::new(),
            lose_stream: CancellationToken::new(),
            stdout: StdMutex::new(Vec::new()),
            inspection_observed: Notify::new(),
            marker_attempts: AtomicUsize::new(0),
            starting: StdMutex::default(),
            slow_collector: AtomicBool::new(false),
            signal_exit_reads: AtomicUsize::new(0),
            signal_reply: StdMutex::new(signal_reply),
            inspection_exit: StdMutex::new(None),
            cleanup_fails: AtomicBool::new(false),
            cleanup_ack_only: AtomicBool::new(false),
            resource_present: AtomicBool::new(true),
            cleanup_attempts: AtomicUsize::new(0),
            sidecar_running: AtomicBool::new(false),
            stop_answers: AtomicUsize::new(usize::MAX),
            end_inspections: CancellationToken::new(),
            removal_event_id: StdMutex::default(),
            image_removals: StdMutex::default(),
        });
        let stop = CancellationToken::new();
        let task = tokio::spawn({
            let remote = remote.clone();
            let stop = stop.clone();
            async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        accepted = listener.accept() => {
                            let (stream, _) = accepted?;
                            connections.spawn(serve(stream, remote.clone()));
                        }
                    }
                }
                while let Some(result) = connections.join_next().await {
                    result??;
                }
                Ok(())
            }
        });
        Ok(Self {
            endpoint,
            remote,
            stop,
            task: Some(task),
        })
    }

    pub(super) async fn shutdown(mut self) -> TestResult {
        self.remote.release.cancel();
        self.remote.allow_signal_start.cancel();
        self.remote.end_inspections.cancel();
        self.stop.cancel();
        match self.task.take() {
            Some(task) => task.await?.map_err(|error| -> Box<dyn Error> { error }),
            None => Ok(()),
        }
    }
}

/// Reads one request, or `None` when the client hangs up before sending any of it. The worker drops requests in
/// flight by design (a removal wait drops its event subscription when it ends and cuts an inspection off at its
/// deadline); on a loaded host the drop can land after the connection opened but before the request was written.
async fn read_request(stream: &mut TcpStream) -> Result<Option<(String, serde_json::Value)>, FixtureError> {
    let mut bytes = Vec::new();
    let (header_end, content_len) = loop {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Err("the Docker client closed before finishing its request headers".into())
            };
        }
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&bytes[..end]);
            let content_len = header
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            break (end + 4, content_len);
        }
    };
    while bytes.len() < header_end + content_len {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            return Err("the Docker client closed before sending its body".into());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let path = String::from_utf8_lossy(&bytes[..header_end])
        .split_whitespace()
        .nth(1)
        .ok_or("the request line has no path")?
        .to_string();
    let body = if content_len == 0 {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes[header_end..header_end + content_len])?
    };
    Ok(Some((path, body)))
}

async fn json_reply(stream: &mut TcpStream, status: &str, body: serde_json::Value) -> Result<(), FixtureError> {
    let body = serde_json::to_vec(&body)?;
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&body).await?;
    Ok(())
}

async fn serve(mut stream: TcpStream, remote: Arc<RemoteExecution>) -> Result<(), FixtureError> {
    let Some((path, body)) = read_request(&mut stream).await? else {
        return Ok(());
    };
    let path = path.split('?').next().unwrap_or_default();
    if path.ends_with("/containers/command-fixture/exec") {
        let command = body["Cmd"].as_array().ok_or("exec create has no command")?;
        if command.first().and_then(|value| value.as_str()) == Some("held-command") {
            return json_reply(&mut stream, "201 Created", serde_json::json!({"Id":"held"})).await;
        }
        if !command
            .iter()
            .any(|arg| arg.as_str().is_some_and(|arg| arg.contains("/proc/[0-9]*/environ")))
        {
            return Err("the marker lookup must read the process environments".into());
        }
        remote.marker_attempts.fetch_add(1, Ordering::SeqCst);
        if remote.slow_collector.load(Ordering::SeqCst) && command.last().and_then(|arg| arg.as_str()) == Some("KILL") {
            *locked(&remote.inspection_exit) = Some(137);
        }
        match remote.signal_reply() {
            SignalReply::ApiError => {
                json_reply(
                    &mut stream,
                    "503 Service Unavailable",
                    serde_json::json!({"message":"signal exec unavailable"}),
                )
                .await
            }
            _ => json_reply(&mut stream, "201 Created", serde_json::json!({"Id":"signal"})).await,
        }
    } else if path.ends_with("/exec/held/start") || path.ends_with("/exec/signal/start") {
        if path.ends_with("/exec/held/start") && remote.hold_start.load(Ordering::SeqCst) {
            remote.start_entered.notify_one();
            remote.allow_start.cancelled().await;
        }
        if path.ends_with("/exec/signal/start") && remote.hold_signal_start.load(Ordering::SeqCst) {
            remote.signal_start_entered.notify_one();
            remote.allow_signal_start.cancelled().await;
        }
        stream
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n")
            .await?;
        if path.ends_with("/exec/held/start") {
            remote.running.store(true, Ordering::SeqCst);
            remote.started.notify_one();
            tokio::select! {
                _ = remote.release.cancelled() => {},
                _ = remote.lose_stream.cancelled() => {
                    drop(stream);
                    remote.release.cancelled().await;
                    remote.running.store(false, Ordering::SeqCst);
                    return Ok(());
                }
            }
            let output = locked(&remote.stdout).clone();
            if !output.is_empty() {
                let mut header = vec![1, 0, 0, 0];
                header.extend_from_slice(&u32::try_from(output.len())?.to_be_bytes());
                stream.write_all(&header).await?;
                stream.write_all(&output).await?;
            }
            remote.running.store(false, Ordering::SeqCst);
        } else if remote.scan_matches() && !remote.slow_collector.load(Ordering::SeqCst) {
            remote.marked_descendant.store(false, Ordering::SeqCst);
            remote.release.cancel();
        }
        Ok(())
    } else if path.ends_with("/exec/held/json") {
        let native_exit = *locked(&remote.inspection_exit);
        remote.inspection_observed.notify_one();
        let starting = locked(&remote.starting).pop_front();
        let state = starting.unwrap_or_else(|| {
            serde_json::json!({
                "ID":"held", "Running":native_exit.is_none() && remote.running.load(Ordering::SeqCst),
                "Pid":4242, "ExitCode":native_exit.unwrap_or(137),
            })
        });
        json_reply(&mut stream, "200 OK", state).await
    } else if path.ends_with("/exec/signal/json") {
        remote.signal_exit_reads.fetch_add(1, Ordering::SeqCst);
        json_reply(
            &mut stream,
            "200 OK",
            serde_json::json!({
                "ID":"signal", "Running":false,
                "ExitCode":if remote.scan_matches() {0} else {1},
            }),
        )
        .await
    } else if path.ends_with("/containers/command-fixture/json") {
        if remote.cleanup_attempts.load(Ordering::SeqCst) > 0
            && remote
                .stop_answers
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
                .is_err()
        {
            remote.end_inspections.cancelled().await;
            return Ok(());
        }
        if remote.resource_present.load(Ordering::SeqCst) {
            json_reply(
                &mut stream,
                "200 OK",
                serde_json::json!({
                    "Id":"command-fixture",
                    "State":{"Paused":false,"Running":remote.running.load(Ordering::SeqCst)},
                }),
            )
            .await
        } else {
            json_reply(
                &mut stream,
                "404 Not Found",
                serde_json::json!({"message":"No such container: command-fixture"}),
            )
            .await
        }
    } else if path.ends_with("/events") {
        let removal_event_id = locked(&remote.removal_event_id).clone();
        if let Some(id) = removal_event_id {
            let event = serde_json::json!({
                "Type": "container",
                "Action": "destroy",
                "Actor": {"ID": id, "Attributes": {}},
                "scope": "local",
            });
            let body = format!("{}\n", serde_json::to_string(&event)?);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await?;
            stream.write_all(body.as_bytes()).await?;
            Ok(())
        } else {
            // An event stream that ends at once: the wait resubscribes and counts no progress.
            json_reply(&mut stream, "200 OK", serde_json::json!({})).await
        }
    } else if path.ends_with("/info") {
        json_reply(&mut stream, "200 OK", serde_json::json!({"ExperimentalBuild":true})).await
    } else if path.ends_with("/containers/probe-source/exec") || path.ends_with("/containers/probe-restored/exec") {
        if remote.probe_passes.load(Ordering::SeqCst) {
            let id = if path.contains("probe-source") {
                "probe-source-ns"
            } else {
                "probe-restored-ns"
            };
            json_reply(&mut stream, "201 Created", serde_json::json!({"Id":id})).await
        } else {
            json_reply(
                &mut stream,
                "503 Service Unavailable",
                serde_json::json!({"message":"probe exec unavailable"}),
            )
            .await
        }
    } else if path.ends_with("/exec/probe-source-ns/start") || path.ends_with("/exec/probe-restored-ns/start") {
        let namespace: &[u8] = if path.contains("probe-source") {
            b"net:[1]\n"
        } else {
            b"net:[2]\n"
        };
        stream
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n")
            .await?;
        let mut frame = vec![1, 0, 0, 0];
        frame.extend_from_slice(&u32::try_from(namespace.len())?.to_be_bytes());
        frame.extend_from_slice(namespace);
        stream.write_all(&frame).await?;
        Ok(())
    } else if path.ends_with("/exec/probe-source-ns/json") || path.ends_with("/exec/probe-restored-ns/json") {
        json_reply(
            &mut stream,
            "200 OK",
            serde_json::json!({"ID":"probe", "Running":false, "ExitCode":0}),
        )
        .await
    } else if path.ends_with("/containers/sidecar-fixture/json") {
        json_reply(
            &mut stream,
            "200 OK",
            serde_json::json!({
                "Id":"sidecar-fixture",
                "State":{"Running":remote.sidecar_running.load(Ordering::SeqCst)},
            }),
        )
        .await
    } else if path.contains("/images/") {
        let in_use = remote.resource_present.load(Ordering::SeqCst);
        locked(&remote.image_removals).push(in_use);
        if in_use {
            json_reply(
                &mut stream,
                "409 Conflict",
                serde_json::json!({"message":"image is being used by a stopped container"}),
            )
            .await
        } else {
            json_reply(&mut stream, "200 OK", serde_json::json!([])).await
        }
    } else {
        Err(format!("unexpected Docker API route: {path}").into())
    }
}
