use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy, Debug)]
enum Tail {
    CorrelatedAbsent,
    WrongRequest,
    WrongExecution,
    Delivered,
    Output,
    RepeatedAbsence,
    NonAbsentStatus,
    UnsolicitedSignal,
    /// The first signal's result arrives only after a second signal was sent.
    StaleSignalResult,
    /// The worker closes the input instead of releasing the command.
    Withdrawn,
    /// The stream ends inside a frame, after the terminal absence: a partial final frame.
    PartialFrame,
    /// The stream carries out-of-band control data after the terminal absence.
    OutOfBand,
    /// The stream ends cleanly on a frame boundary after a family report, without the terminal absence.
    EndsWithoutAbsence,
    /// A single family report names more members than the worker can pin.
    OversizedFamily,
    /// The transport itself fails: the connection is reset mid-read after a family report.
    TransportError,
}

struct Api {
    endpoint: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Api {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn request(stream: &mut TcpStream) -> anyhow::Result<String> {
    let mut bytes = Vec::new();
    let (end, length) = loop {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).await?;
        ensure!(
            count > 0 && bytes.len() + count <= 65536,
            "invalid fixture HTTP request"
        );
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            let header = std::str::from_utf8(&bytes[..end])?;
            let length = header
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length").then_some(value.trim())
                })
                .unwrap_or("0")
                .parse::<usize>()?;
            ensure!(length <= 65536, "fixture HTTP body exceeds its bound");
            break (end + 4, length);
        }
    };
    while bytes.len() < end + length {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).await?;
        ensure!(count > 0, "fixture HTTP request ended early");
        bytes.extend_from_slice(&chunk[..count]);
    }
    Ok(std::str::from_utf8(&bytes[..end])?
        .split_whitespace()
        .nth(1)
        .context("fixture HTTP path is missing")?
        .to_owned())
}

async fn reply(stream: &mut TcpStream, body: serde_json::Value) -> anyhow::Result<()> {
    let body = serde_json::to_vec(&body)?;
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    stream.write_all(&body).await?;
    Ok(())
}

async fn events(stream: &mut TcpStream, events: &[EventWire]) -> anyhow::Result<()> {
    let mut bytes = Vec::new();
    for event in events {
        serde_json::to_writer(&mut bytes, event)?;
        bytes.push(b'\n');
    }
    let mut header = vec![1, 0, 0, 0];
    header.extend_from_slice(&u32::try_from(bytes.len())?.to_be_bytes());
    stream.write_all(&header).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}

async fn control(stream: &mut TcpStream) -> anyhow::Result<CommandWire> {
    let mut bytes = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            return Ok(serde_json::from_slice(&bytes)?);
        }
        ensure!(
            bytes.len() < protocol::MAX_FRAME_BYTES,
            "fixture control exceeds its bound"
        );
        bytes.push(byte);
    }
}

/// Arms an abortive close: a zero linger sends RST when the socket is dropped, so the reader fails
/// with a transport error instead of seeing the stream end. The reset takes effect on drop.
fn reset_on_close(stream: &TcpStream) -> std::io::Result<()> {
    stream.set_zero_linger()
}

fn absence(id: &ExecutionId) -> EventWire {
    EventWire::FamilyAbsent {
        execution_id: id.clone(),
        released: protocol::ReleaseState::Released,
        root_exit_code: Some(0),
        root_signal: None,
        timed_out: protocol::TimeoutState::WithinDeadline,
        canceled: protocol::Cancellation::Active,
        reaped_count: 1,
        stdout_truncated: protocol::Truncation::Complete,
        stderr_truncated: protocol::Truncation::Complete,
    }
}

/// What a supervisor reports whose input closed before its command was released.
fn withdrawal(id: &ExecutionId) -> EventWire {
    EventWire::FamilyAbsent {
        execution_id: id.clone(),
        released: protocol::ReleaseState::Held,
        root_exit_code: None,
        root_signal: None,
        timed_out: protocol::TimeoutState::WithinDeadline,
        canceled: protocol::Cancellation::Canceled,
        reaped_count: 1,
        stdout_truncated: protocol::Truncation::Complete,
        stderr_truncated: protocol::Truncation::Complete,
    }
}

async fn signal_request(stream: &mut TcpStream, id: &ExecutionId) -> anyhow::Result<(u64, i32)> {
    match control(stream).await? {
        CommandWire::Signal {
            execution_id,
            request_id,
            signal,
        } if execution_id == *id => Ok((request_id, signal)),
        _ => anyhow::bail!("fixture expected Signal"),
    }
}

async fn supervisor(stream: &mut TcpStream, id: ExecutionId, tail: Tail) -> anyhow::Result<()> {
    stream
        .write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n")
        .await?;
    events(
        stream,
        &[EventWire::Hello {
            version: protocol::VERSION,
            execution_id: id.clone(),
            environment: BTreeMap::new(),
        }],
    )
    .await?;
    ensure!(
        matches!(control(stream).await?, CommandWire::Init { execution_id, .. } if execution_id == id),
        "fixture expected Init"
    );
    events(
        stream,
        &[EventWire::Ready {
            version: protocol::VERSION,
            execution_id: id.clone(),
            helper: Identity {
                pid: 41,
                start_time: 100,
            },
            root: Identity {
                pid: 42,
                start_time: 101,
            },
            process_group: 42,
            session: 42,
        }],
    )
    .await?;
    if matches!(tail, Tail::Withdrawn) {
        ensure!(stream.read_u8().await.is_err(), "fixture expected its input to close");
        return events(stream, &[withdrawal(&id)]).await;
    }
    ensure!(
        matches!(control(stream).await?, CommandWire::Release { execution_id } if execution_id == id),
        "fixture expected Release"
    );
    events(
        stream,
        &[
            EventWire::Released {
                execution_id: id.clone(),
            },
            EventWire::Output {
                execution_id: id.clone(),
                stream: protocol::Stream::Stdout,
                data: b"owned-output".to_vec(),
            },
        ],
    )
    .await?;
    if matches!(tail, Tail::TransportError) {
        // A family report and an answered signal prove the collector is reading, then the transport
        // fails mid-read: the collector's read errors instead of reaching the stream's end, so nothing
        // may record a clean, frame-aligned end.
        events(
            stream,
            &[EventWire::Family {
                execution_id: id.clone(),
                members: vec![Identity {
                    pid: 44,
                    start_time: 103,
                }],
            }],
        )
        .await?;
        let (request_id, signal) = signal_request(stream, &id).await?;
        events(
            stream,
            &[EventWire::SignalResult {
                execution_id: id.clone(),
                request_id,
                signal,
                delivered: Delivery::Delivered,
            }],
        )
        .await?;
        reset_on_close(stream)?;
        return Ok(());
    }
    if matches!(tail, Tail::OversizedFamily) {
        // A full report at the pinning bound, then a growth report naming new members: the pins must stop
        // at the bound so the sealed census's argument list stays within its limit, and the family is
        // marked unprovable.
        let full = (2..(MAX_FAMILY_MEMBERS as u32 + 2))
            .map(|pid| Identity {
                pid,
                start_time: u64::from(pid) + 1000,
            })
            .collect();
        let growth = (5000..5033)
            .map(|pid| Identity {
                pid,
                start_time: u64::from(pid) + 1000,
            })
            .collect();
        events(
            stream,
            &[
                EventWire::Family {
                    execution_id: id.clone(),
                    members: full,
                },
                EventWire::Family {
                    execution_id: id.clone(),
                    members: growth,
                },
            ],
        )
        .await?;
        return Ok(());
    }
    if matches!(tail, Tail::EndsWithoutAbsence) {
        // A family report, then the stream ends on a frame boundary with no terminal absence — what a
        // collector sees when the guest destroys the supervisor before it reports absence. The concurrent
        // signal is drained first: closing with unread input would send RST and turn the clean end into a
        // transport error.
        events(
            stream,
            &[EventWire::Family {
                execution_id: id.clone(),
                members: vec![Identity {
                    pid: 43,
                    start_time: 102,
                }],
            }],
        )
        .await?;
        let _ = signal_request(stream, &id).await?;
        return Ok(());
    }
    let (mut request_id, mut signal) = signal_request(stream, &id).await?;
    if matches!(tail, Tail::StaleSignalResult) {
        let stale = EventWire::SignalResult {
            execution_id: id.clone(),
            request_id,
            signal,
            delivered: Delivery::Delivered,
        };
        (request_id, signal) = signal_request(stream, &id).await?;
        events(stream, &[stale]).await?;
    }
    events(
        stream,
        &[
            EventWire::RootExited {
                execution_id: id.clone(),
                exit_code: Some(0),
                signal: None,
            },
            absence(&id),
        ],
    )
    .await?;
    let response = EventWire::SignalResult {
        execution_id: if matches!(tail, Tail::WrongExecution) {
            ExecutionId::new("foreign")?
        } else {
            id.clone()
        },
        request_id: if matches!(tail, Tail::WrongRequest) {
            request_id + 1
        } else {
            request_id
        },
        signal,
        delivered: Delivery::from(matches!(tail, Tail::Delivered)),
    };
    let status = EventWire::Status {
        execution_id: id.clone(),
        phase: if matches!(tail, Tail::NonAbsentStatus) {
            protocol::Phase::Running
        } else {
            protocol::Phase::Absent
        },
    };
    let mut trailing = vec![response, status];
    match tail {
        Tail::Output => trailing.push(EventWire::Output {
            execution_id: id.clone(),
            stream: protocol::Stream::Stdout,
            data: b"late".to_vec(),
        }),
        Tail::RepeatedAbsence => trailing.push(absence(&id)),
        Tail::UnsolicitedSignal => trailing.push(EventWire::SignalResult {
            execution_id: id.clone(),
            request_id: request_id + 1,
            signal,
            delivered: Delivery::NotDelivered,
        }),
        _ => {}
    }
    events(stream, &trailing).await?;
    ensure!(
        matches!(control(stream).await?, CommandWire::Acknowledge { execution_id } if execution_id == id),
        "fixture expected absence acknowledgement"
    );
    if matches!(tail, Tail::PartialFrame) {
        // A frame whose promised body never arrives: the stream ends inside it.
        let body = br#"{"kind":"Status","execution_id""#;
        let mut header = vec![1, 0, 0, 0];
        header.extend_from_slice(&u32::try_from(body.len())?.to_be_bytes());
        header.extend_from_slice(body);
        stream.write_all(&header).await?;
        return Ok(());
    }
    if matches!(tail, Tail::OutOfBand) {
        // Control data outside the framed supervisor protocol on the stderr channel.
        let mut header = vec![2, 0, 0, 0];
        header.extend_from_slice(&u32::try_from(5)?.to_be_bytes());
        header.extend_from_slice(b"noise");
        stream.write_all(&header).await?;
        return Ok(());
    }
    Ok(())
}

async fn route(stream: &mut TcpStream, id: ExecutionId, tail: Tail) -> anyhow::Result<()> {
    let path = request(stream).await?;
    if path.ends_with("/containers/supervisor-fixture/exec") {
        reply(stream, serde_json::json!({"Id":"supervisor"})).await
    } else if path.ends_with("/exec/supervisor/start") {
        supervisor(stream, id, tail).await
    } else if path.ends_with("/exec/supervisor/json") {
        reply(
            stream,
            serde_json::json!({"ID":"supervisor","Running":false,"ExitCode":0,"Pid":0}),
        )
        .await
    } else {
        anyhow::bail!("unexpected supervisor fixture HTTP route")
    }
}

impl Api {
    async fn start(id: ExecutionId, tail: Tail) -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                let id = id.clone();
                connections.spawn(async move {
                    let _ = route(&mut stream, id, tail).await;
                });
            }
        });
        Ok(Self { endpoint, task })
    }
}

async fn ready(
    tail: Tail,
) -> anyhow::Result<(Api, Controller, tokio::task::JoinHandle<anyhow::Result<CommandOutput>>)> {
    let id = ExecutionId::new("controlled-exit-race")?;
    let api = Api::start(id.clone(), tail).await?;
    let docker = Docker::connect_with_http(&api.endpoint, 10, bollard::API_DEFAULT_VERSION)?;
    let request: RunCommandRequest = serde_json::from_value(serde_json::json!({
        "lease_id":"supervisor-fixture", "command":["true"], "detached":true,
    }))?;
    let (controller, launch) = prepare(&trogon_sandbox_contract::ExecutionId::new(id.as_str()), request)?;
    let collector = tokio::spawn(async move {
        collect(
            &docker,
            "supervisor-fixture",
            vec!["supervisor".into()],
            None,
            &BTreeMap::new(),
            None,
            None,
            None,
            OutputRetention::Buffer,
            Some(1024),
            None,
            &RedactionSet::default(),
            launch,
        )
        .await
    });
    controller.ready().await?;
    Ok((api, controller, collector))
}

async fn released(
    tail: Tail,
) -> anyhow::Result<(Api, Controller, tokio::task::JoinHandle<anyhow::Result<CommandOutput>>)> {
    let (api, controller, collector) = ready(tail).await?;
    controller.release().await?;
    Ok((api, controller, collector))
}

async fn case(tail: Tail) -> anyhow::Result<(anyhow::Result<CommandOutput>, anyhow::Result<bool>, Controller)> {
    let (_api, controller, collector) = released(tail).await?;
    let (signal, output) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(controller.signal(15), collector)
    })
    .await
    .context("deterministic supervisor transport fixture exceeded its bound")?;
    Ok((output?, signal, controller))
}

#[tokio::test]
async fn in_flight_signal_after_natural_family_absence_preserves_completed_output() -> anyhow::Result<()> {
    let (output, signal, controller) = case(Tail::CorrelatedAbsent).await?;
    let output = output.context("legitimate in-flight absent signal response invalidated completed output")?;
    ensure!(!signal?, "already absent family reported signal delivery");
    ensure!(
        output.exit_code == 0
            && output.stdout == b"owned-output"
            && output.stderr.is_empty()
            && output.timed_out == CommandTimeoutStatus::WithinDeadline
            && output.truncated == OutputTruncation::Complete,
        "natural completion output changed"
    );
    ensure!(
        !controller.signal(15).await?,
        "completed command did not remain a signal no-op"
    );
    Ok(())
}

/// A supervisor stream that ends inside a frame or carries out-of-band control data never proves a clean
/// end: the collector errors, so a destroyed-custody takeover cannot settle on its family report.
#[tokio::test]
async fn a_partial_final_frame_or_out_of_band_data_fails_the_collector() -> anyhow::Result<()> {
    for tail in [Tail::PartialFrame, Tail::OutOfBand] {
        let (output, _, controller) = case(tail).await?;
        ensure!(
            output.is_err(),
            "a broken supervisor stream earned completed output for {tail:?}"
        );
        ensure!(
            !controller.stream_ended_cleanly(),
            "a broken supervisor stream ({tail:?}) recorded a clean end, so its family report would look final"
        );
    }
    Ok(())
}

/// A stream that ends cleanly on a frame boundary — even without the supervisor's terminal absence, as after
/// the guest destroys the supervisor — proves every family frame was read, so its report is final.
#[tokio::test]
async fn a_clean_stream_end_without_terminal_absence_still_proves_the_family_report_final() -> anyhow::Result<()> {
    let (output, _, controller) = case(Tail::EndsWithoutAbsence).await?;
    ensure!(
        output.is_err(),
        "a stream without terminal absence earned completed output"
    );
    ensure!(
        controller.stream_ended_cleanly(),
        "a clean frame-aligned stream end did not record a final family report"
    );
    Ok(())
}

/// A family report larger than the pinning bound stops at the bound: the extra members are not pinned,
/// the family is marked unprovable, and the pins fit the sealed census's argument limit.
#[tokio::test]
async fn an_oversized_family_report_pins_only_up_to_the_bound() -> anyhow::Result<()> {
    let (_, _, controller) = case(Tail::OversizedFamily).await?;
    let (family, capped) = controller.family_report();
    ensure!(capped, "an oversized family report was not marked unprovable");
    ensure!(
        family.len() == MAX_FAMILY_MEMBERS,
        "the pins ({}) must stop at the bound {MAX_FAMILY_MEMBERS}",
        family.len()
    );
    Ok(())
}

/// A transport failure of the supervisor stream itself — the connection resets mid-read after a family
/// report — must not record a clean end: the family report it fed the controller is incomplete, so a
/// destroyed-custody takeover cannot settle on it.
#[tokio::test]
async fn a_transport_error_does_not_record_a_clean_stream_end() -> anyhow::Result<()> {
    let (output, _, controller) = case(Tail::TransportError).await?;
    ensure!(output.is_err(), "a reset supervisor stream earned completed output");
    ensure!(
        !controller.stream_ended_cleanly(),
        "a reset supervisor stream recorded a clean end, so its family report would look final"
    );
    Ok(())
}

#[tokio::test]
async fn malformed_post_absence_frames_cannot_confirm_command_completion() -> anyhow::Result<()> {
    for tail in [
        Tail::WrongRequest,
        Tail::WrongExecution,
        Tail::Delivered,
        Tail::Output,
        Tail::RepeatedAbsence,
        Tail::NonAbsentStatus,
        Tail::UnsolicitedSignal,
    ] {
        let (output, _, _) = case(tail).await?;
        ensure!(
            output.is_err(),
            "malformed post-absence control earned completed output"
        );
    }
    Ok(())
}

#[derive(Default)]
struct WriteState {
    unblocked: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    waker: std::sync::Mutex<Option<std::task::Waker>>,
    bytes: std::sync::Mutex<Vec<u8>>,
    shutdown: std::sync::atomic::AtomicBool,
    dropped: std::sync::atomic::AtomicBool,
}

impl WriteState {
    fn unblock(&self) {
        self.unblocked.store(true, Ordering::Release);
        if let Some(waker) = self
            .waker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            waker.wake();
        }
    }
}

struct BlockedInput(Arc<WriteState>);

impl Drop for BlockedInput {
    fn drop(&mut self) {
        self.0.dropped.store(true, Ordering::Release);
    }
}

impl tokio::io::AsyncWrite for BlockedInput {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if !self.0.unblocked.load(Ordering::Acquire) {
            *self.0.waker.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(context.waker().clone());
            self.0.entered.notify_one();
            return std::task::Poll::Pending;
        }
        self.0
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend_from_slice(bytes);
        std::task::Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.0.shutdown.store(true, Ordering::Release);
        std::task::Poll::Ready(Ok(()))
    }
}

fn held_release() -> anyhow::Result<(Controller, Launch)> {
    prepare(
        &trogon_sandbox_contract::ExecutionId::new("held-release"),
        serde_json::from_value(serde_json::json!({
            "lease_id":"supervisor-fixture", "command":["true"], "detached":true,
        }))?,
    )
}

async fn blocked_release(expire: bool) -> anyhow::Result<()> {
    let (controller, launch) = held_release()?;
    let state = Arc::new(WriteState::default());
    let writing = tokio::spawn(writer(
        Box::pin(BlockedInput(state.clone())),
        launch.receiver,
        controller.clone(),
    ));
    let sending = tokio::spawn({
        let controller = controller.clone();
        async move {
            controller
                .send(CommandWire::Release {
                    execution_id: controller.id.clone(),
                })
                .await
        }
    });
    state.entered.notified().await;
    if expire {
        tokio::time::advance(Duration::from_secs(6)).await;
        ensure!(
            sending.await?.is_err(),
            "blocked release did not reach the real control-write deadline"
        );
    }
    controller.close();
    state.unblock();
    tokio::time::timeout(Duration::from_secs(1), writing).await??;
    ensure!(
        state.shutdown.load(Ordering::Acquire) && state.dropped.load(Ordering::Acquire),
        "closed native input was not shut down and dropped"
    );
    ensure!(
        !state
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&b'\n'),
        "closed or expired release completed a late executable frame"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn close_retracts_a_blocked_release_before_its_frame_completes() -> anyhow::Result<()> {
    blocked_release(false).await
}

#[tokio::test(start_paused = true)]
async fn expired_release_cannot_complete_after_controller_closes() -> anyhow::Result<()> {
    blocked_release(true).await
}

#[tokio::test]
async fn a_fully_written_release_remains_uncertain_until_native_acknowledgement() -> anyhow::Result<()> {
    let (controller, launch) = held_release()?;
    let state = Arc::new(WriteState::default());
    state.unblock();
    let writing = tokio::spawn(writer(
        Box::pin(BlockedInput(state.clone())),
        launch.receiver,
        controller.clone(),
    ));
    controller
        .send(CommandWire::Release {
            execution_id: controller.id.clone(),
        })
        .await?;
    ensure!(
        state
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .ends_with(b"\n"),
        "fixture never wrote the complete release frame"
    );
    controller.close();
    writing.await?;
    ensure!(
        !controller.released() && controller.completion().is_none(),
        "write completion invented native release or family absence"
    );
    ensure!(
        controller.absent().await.is_err(),
        "fully written but unacknowledged release invented cleanup"
    );
    Ok(())
}

#[tokio::test]
async fn a_late_result_for_a_timed_out_signal_does_not_fail_the_command() -> anyhow::Result<()> {
    let (_api, controller, collector) = released(Tail::StaleSignalResult).await?;
    // The supervisor holds the first result back until a second signal is
    // sent; its caller gives up waiting first, as a 10s wait would.
    ensure!(
        tokio::time::timeout(Duration::from_millis(200), controller.signal(15))
            .await
            .is_err(),
        "fixture answered the first signal before the second"
    );
    let second = controller.signal(9).await;
    let output = tokio::time::timeout(Duration::from_secs(5), collector).await??;
    let output = output.context("a stale signal result failed a command that completed")?;
    ensure!(!second?, "the second signal reported delivery to an absent family");
    ensure!(
        output.exit_code == 0 && output.stdout == b"owned-output",
        "completed output changed"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn closing_the_controller_wakes_a_waiter_at_once() -> anyhow::Result<()> {
    let (controller, _launch) = held_release()?;
    let waiting = tokio::spawn({
        let controller = controller.clone();
        async move { controller.ready().await }
    });
    tokio::task::yield_now().await;
    controller.close();
    let woke = tokio::time::timeout(Duration::from_secs(1), waiting).await;
    ensure!(
        matches!(woke, Ok(Ok(Err(_)))),
        "a closed controller left its waiter asleep until the wait deadline"
    );
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_launch_completes_without_acknowledging_its_absence() -> anyhow::Result<()> {
    let (_api, controller, collector) = ready(Tail::Withdrawn).await?;
    controller.close();
    let output = tokio::time::timeout(Duration::from_secs(5), collector).await??;
    let output = output.context("a withdrawn launch was reported as a transport failure")?;
    let completion = controller.completion().context("withdrawn launch has no completion")?;
    ensure!(!completion.released && completion.canceled && !controller.release_attempted());
    ensure!(output.exit_code == 137 && output.stdout.is_empty());
    Ok(())
}
