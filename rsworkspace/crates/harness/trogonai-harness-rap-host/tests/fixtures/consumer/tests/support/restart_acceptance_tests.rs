use super::*;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::num::NonZeroU64;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::Instant;
use trogonai_harness_agent::external_work::{ExternalReceipt, ExternalWorkError};
use trogonai_harness_host::handoff::HandoffError;
use trogonai_harness_host::journal::{JournalEpoch, JournalStore, LoadBounds};
use trogonai_harness_types::ContentHasher;

const CONTROL_CAP: usize = 32 * 1024;
const STREAM_CAP: usize = 64 * 1024;
// Bounds the read that hashes this test binary, so a runaway or swapped file
// cannot stall a child past RESTART_CHILD_LIMIT. Cargo dev builds of this
// binary already reach 200 to 230 MB, so the cap sits well above that while
// staying finite.
const EXECUTABLE_CAP: u64 = 1024 * 1024 * 1024;
// Each child also hashes its executable and syncs its proof records to disk.
const RESTART_CHILD_LIMIT: Duration = Duration::from_secs(30);
// Every request in this test crosses a process boundary and waits on fsynced
// journal state on the other side, so a loaded machine can legitimately take
// longer than a second. A transport timeout shorter than that turns a slow
// disk into an Indeterminate dispatch before the peer has answered. The whole
// phase stays bounded by RESTART_CHILD_LIMIT, so these only have to sit under it.
const RESTART_HTTP_LIMIT: Duration = Duration::from_secs(10);
const RESTART_CLIENT_LIMIT: Duration = Duration::from_secs(15);
const CHILD_TEST: &str = "restart_acceptance_tests::native_restart_child_entry";
const CHILD_MARKER: &str = "TROGONAI_AGENT_RAP_RESTART_CHILD";
const ARTIFACT_ROOT: &str = "TROGONAI_AGENT_RAP_RESTART_ARTIFACT_ROOT";

fn fixed<T>(result: Result<T, impl std::fmt::Debug>, message: &'static str) -> io::Result<T> {
    result.map_err(|_| io::Error::other(message))
}

fn text<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| io::Error::other("child control text missing"))
}

fn number(value: &Value, field: &str) -> io::Result<u64> {
    value[field]
        .as_u64()
        .ok_or_else(|| io::Error::other("child control number missing"))
}

fn bytes(value: &Value, field: &str) -> io::Result<Vec<u8>> {
    let values = value[field]
        .as_array()
        .ok_or_else(|| io::Error::other("child control bytes missing"))?;
    ensure(values.len() <= CONTROL_CAP, "child control byte cap")?;
    values
        .iter()
        .map(|v| {
            v.as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| io::Error::other("child control byte invalid"))
        })
        .collect()
}

fn bounded_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = fixed(File::open(path), "proof file unavailable")?;
    ensure(
        fixed(file.metadata(), "proof file metadata unavailable")?.len() <= limit as u64,
        "proof file cap",
    )?;
    let mut data = Vec::new();
    fixed(
        file.take(limit as u64 + 1).read_to_end(&mut data),
        "proof file read failed",
    )?;
    ensure(data.len() <= limit, "proof file grew beyond cap")?;
    Ok(data)
}

fn executable_hash() -> io::Result<String> {
    let path = fixed(std::env::current_exe(), "child executable unavailable")?;
    let size = fixed(std::fs::metadata(&path), "child executable metadata unavailable")?.len();
    ensure(size <= EXECUTABLE_CAP, "child executable cap")?;
    let mut file = fixed(File::open(path), "child executable read unavailable")?;
    let mut block = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    let mut hasher = ContentHasher::new();
    loop {
        let count = fixed(file.read(&mut block), "child executable read failed")?;
        if count == 0 {
            break;
        }
        total = total.saturating_add(count as u64);
        ensure(total <= EXECUTABLE_CAP, "child executable grew beyond cap")?;
        hasher.update(&block[..count]);
    }
    ensure(total == size, "child executable size changed")?;
    Ok(hasher.finish().to_string())
}

fn source_hash() -> String {
    ContentHash::of(include_bytes!("../native_composition.rs")).to_string()
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let data = fixed(serde_json::to_vec(value), "proof JSON encode failed")?;
    ensure(data.len() <= CONTROL_CAP, "proof JSON cap")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("proof filename invalid"))?;
    let temporary = path.with_file_name(format!("{name}.pending.internal.trogonai.md"));
    let mut file = fixed(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary),
        "exclusive proof output unavailable",
    )?;
    fixed(file.write_all(&data), "proof write failed")?;
    fixed(file.sync_all(), "proof sync failed")?;
    drop(file);
    fixed(
        std::fs::hard_link(&temporary, path),
        "exclusive atomic proof publication failed",
    )?;
    fixed(std::fs::remove_file(temporary), "proof temporary cleanup failed")
}

fn read_json(path: &Path) -> io::Result<Value> {
    fixed(
        serde_json::from_slice(&bounded_file(path, CONTROL_CAP)?),
        "proof JSON invalid",
    )
}

fn artifact_path(config: &Value, name: &str) -> io::Result<PathBuf> {
    Ok(PathBuf::from(text(config, "artifacts")?).join(name))
}

fn child_record(config: &Value, name: &str, mut record: Value) -> io::Result<()> {
    let fields = record
        .as_object_mut()
        .ok_or_else(|| io::Error::other("proof object required"))?;
    fields.insert("pid".to_owned(), json!(std::process::id()));
    fields.insert("phase".to_owned(), config["phase"].clone());
    fields.insert("source_hash".to_owned(), json!(source_hash()));
    fields.insert("executable_hash".to_owned(), json!(executable_hash()?));
    write_json(&artifact_path(config, name)?, &record)
}

fn store_at(config: &Value) -> io::Result<Arc<DurableJournalStore>> {
    let path = PathBuf::from(text(config, "store")?);
    fixed(
        DurableJournalStore::new(
            PrivateStore::new(fixed(open_private_dir(&path), "child native admission failed")?),
            Arc::new(SystemClock::new()),
            Arc::new(BlockingTimer),
            CancelToken::new(),
            DurableJournalLimits::default(),
        ),
        "child native store configuration failed",
    )
    .map(Arc::new)
}

fn native(config: &Value, root_field: &str) -> io::Result<NativeHttpTransport> {
    fixed(
        NativeHttpTransport::with_admitted_roots(
            RESTART_HTTP_LIMIT,
            AdmittedTlsRoots::admitted(vec![bytes(config, root_field)?]),
        ),
        "child native TLS configuration failed",
    )
}

fn operation(config: &Value) -> io::Result<RegisteredOperation> {
    fixed(
        serde_json::from_value(config["prepared"]["operation"].clone()),
        "retained registration invalid",
    )
}

fn callback_address(url: &str) -> io::Result<std::net::SocketAddr> {
    let uri: http::Uri = fixed(url.parse(), "callback URL invalid")?;
    ensure(
        uri.scheme_str() == Some("https")
            && uri.host() == Some("127.0.0.1")
            && uri.path() == "/rap/callback"
            && uri.query().is_none(),
        "callback endpoint not admitted",
    )?;
    let port = uri
        .port_u16()
        .ok_or_else(|| io::Error::other("callback port missing"))?;
    ensure(
        url == format!("https://127.0.0.1:{port}/rap/callback"),
        "callback URL is not canonical",
    )?;
    Ok(std::net::SocketAddr::from(([127, 0, 0, 1], port)))
}

fn outbound(config: &Value, http: NativeHttpTransport) -> io::Result<RapOutbound> {
    Ok(RapOutbound::new(
        OutboundBinding::new(
            producer(),
            group(),
            AdmittedRapEndpoint::admitted(
                text(config, "base_url")?.to_owned(),
                text(config, "invocation_url")?.to_owned(),
            ),
            CallbackDestination::admitted(text(&config["prepared"], "callback_url")?.to_owned()),
            ReadOnlyTool::admitted(tool()),
            SecretBytes::new(bytes(config, "outbound_credential")?),
        ),
        Arc::new(http),
        None,
    ))
}

fn epoch(value: u64) -> io::Result<JournalEpoch> {
    NonZeroU64::new(value)
        .map(JournalEpoch::new)
        .ok_or_else(|| io::Error::other("retained claim epoch invalid"))
}

fn claim_request(worker: &str, predecessor: Option<JournalEpoch>, deadline: i64) -> ClaimRequest {
    ClaimRequest {
        journal_id: group(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(deadline),
        recovery_limit: RecoveryLimit::new(4).unwrap(),
    }
}

async fn initial_dispatch(config: &Value) -> io::Result<()> {
    let store = store_at(config)?;
    let callback_reservation = fixed(TcpListener::bind(("127.0.0.1", 0)).await, "callback reservation failed")?;
    let port = fixed(callback_reservation.local_addr(), "callback reservation address failed")?.port();
    let callback_url = format!("https://127.0.0.1:{port}/rap/callback");
    let expected = format!(
            "{{\"operation\":\"read_status\",\"arguments\":{{\"resource\":\"sample\"}},\"id\":\"native-operation\",\"call_id\":\"provider-call-original\",\"callback_url\":\"{callback_url}\",\"group_id\":\"native-rap-session\"}}"
        ).into_bytes();
    ensure(expected.len() <= MAX_INVOCATION_BYTES, "initial invocation body cap")?;
    let registration = RegisteredOperation {
        id: ExternalOperationId::new("native-operation").unwrap(),
        call: ToolCall::local(
            ToolCallId::new("provider-call-original").unwrap(),
            tool(),
            r#"{"resource":"sample"}"#.to_owned(),
        ),
        request_digest: digest(text(config, "invocation_url")?, &expected),
    };
    let owner = seed(store.clone(), Arc::new(SystemClock::new()), &registration).await?;
    let prepared = json!({
        "operation": registration, "callback_url": callback_url,
        "wire": String::from_utf8(expected).unwrap(),
        "claim_epoch": owner.epoch().get(), "claim_deadline": owner.deadline().as_millis(),
    });
    child_record(config, "a-prepared.internal.trogonai.md", prepared.clone())?;
    let mut start = [0_u8; 1];
    fixed(
        std::io::stdin().read_exact(&mut start),
        "initial dispatch start was not received",
    )?;
    ensure(start == [1], "initial dispatch start refused")?;
    let mut actual = config.clone();
    actual["prepared"] = prepared.clone();
    let transport = outbound(&actual, native(config, "outgoing_root")?)?;
    let inbox = ExternalInbox::new(store, group(), producer());
    let result = fixed(
        tokio::time::timeout(
            RESTART_CLIENT_LIMIT,
            inbox.dispatch(&owner, &registration.id, &transport),
        )
        .await,
        "initial claimed dispatch deadline",
    )?;
    ensure(
        fixed(result, "initial claimed dispatch failed")? == DispatchState::Indeterminate,
        "HTTP200 without admitted status must remain indeterminate",
    )?;
    ensure(
        fixed(
            inbox.dispatch_status(&registration.id).await,
            "initial persisted status unavailable",
        )? == DispatchState::Indeterminate,
        "initial uncertainty was not durable",
    )?;
    ensure(
        fixed(inbox.pending().await, "initial pending read failed")?.is_empty(),
        "callback preceded process termination",
    )?;
    child_record(
        config,
        "a-ready.internal.trogonai.md",
        json!({
            "dispatch":"indeterminate", "claim_epoch":owner.epoch().get(),
        }),
    )?;
    let _reservation = callback_reservation;
    std::future::pending::<io::Result<()>>().await
}

async fn callback_receiver(config: &Value, lose_reply: bool) -> io::Result<ExternalReceipt> {
    let store = store_at(config)?;
    let registration = operation(config)?;
    let inbox = ExternalInbox::new(store.clone(), group(), producer());
    let before = fixed(inbox.pending().await, "restarted pending read failed")?;
    ensure(
        if lose_reply {
            before.is_empty()
        } else {
            before.len() == 1
        },
        "restarted pending premise failed",
    )?;
    let expected_receipt: Option<ExternalReceipt> = if lose_reply {
        None
    } else {
        Some(fixed(
            serde_json::from_value(config["lost_receipt"].clone()),
            "lost acknowledgement receipt invalid",
        )?)
    };
    if let Some(expected) = &expected_receipt {
        ensure(
            &before[0].receipt == expected,
            "restart changed retained lost-ack receipt",
        )?;
    }
    let listener = fixed(
        TcpListener::bind(callback_address(text(&config["prepared"], "callback_url")?)?).await,
        "restarted callback bind failed",
    )?;
    let (tls, root) = tls_material();
    child_record(
        config,
        if lose_reply {
            "b-ready.internal.trogonai.md"
        } else {
            "c-ready.internal.trogonai.md"
        },
        json!({"root":root, "callback_url":config["prepared"]["callback_url"]}),
    )?;
    let (socket, _) = fixed(
        fixed(
            tokio::time::timeout(PEER_LIMIT, listener.accept()).await,
            "restart callback accept deadline",
        )?,
        "restart callback accept failed",
    )?;
    drop(listener);
    let observed = Arc::new(Observation::default());
    observed.callback_connections.fetch_add(1, Ordering::SeqCst);
    let fence = Fence(observed.clone());
    let tls = fixed(
        fixed(
            tokio::time::timeout(
                PEER_LIMIT,
                TlsAcceptor::from(tls).accept(FencedIo {
                    inner: socket,
                    fence: fence.clone(),
                }),
            )
            .await,
            "restart callback TLS deadline",
        )?,
        "restart callback TLS failed",
    )?;
    let verifier = Arc::new(Verifier {
        credential: SecretBytes::new(bytes(config, "callback_credential")?),
        calls: AtomicUsize::new(0),
    });
    let adapter = Arc::new(CallbackHttp::new(Arc::new(RapHost::new(
        ProducerBinding::new(
            store.clone(),
            producer(),
            group(),
            ReadOnlyTool::admitted(tool()),
            verifier.clone(),
        ),
        registration.clone(),
    ))));
    let retained = Arc::new(Mutex::new(None::<ExternalReceipt>));
    let loss_injected = Arc::new(AtomicBool::new(false));
    let service_observed = observed.clone();
    let service_verifier = verifier.clone();
    let service_receipt = retained.clone();
    let service_loss = loss_injected.clone();
    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
        let valid_route = request.uri().path() == "/rap/callback" && request.uri().query().is_none();
        let request = request.map(|inner| ProbedBody {
            inner,
            verifier: service_verifier.clone(),
            observed: service_observed.clone(),
        });
        service_observed.adapter_calls.fetch_add(1, Ordering::SeqCst);
        let response = adapter.handle(request, Arc::new(fence.clone()));
        let store = store.clone();
        let registration = registration.clone();
        let observed = service_observed.clone();
        let retained = service_receipt.clone();
        let loss = service_loss.clone();
        let expected = expected_receipt.clone();
        async move {
            ensure(valid_route, "restart callback route mismatch")?;
            let response = fixed(response.await, "restart outer callback failed")?;
            ensure(
                response.status() == StatusCode::OK,
                "restart callback was not acknowledged",
            )?;
            let pending = fixed(
                ExternalInbox::new(store.clone(), group(), producer()).pending().await,
                "restart acknowledged pending read failed",
            )?;
            ensure(
                pending.len() == 1
                    && pending[0].receipt.producer == producer()
                    && pending[0].receipt.operation == registration.id
                    && pending[0].receipt.delivery.as_str() == registration.id.as_str()
                    && pending[0].result.call == registration.call.id
                    && pending[0].result.tool_name == registration.call.name
                    && pending[0].result.output == TEXT
                    && pending[0].result.status == PersistedToolStatus::Success
                    && pending[0].result.images.is_empty()
                    && pending[0].result.stored_images.is_empty(),
                "restart durable result identity mismatch",
            )?;
            if let Some(expected) = expected {
                ensure(pending[0].receipt == expected, "exact callback retry changed receipt")?;
            }
            let journal = fixed(Journal::open(store, group()).await, "restart journal unavailable")?;
            let entry = journal
                .state()
                .external_operations()
                .iter()
                .find(|entry| entry.registration().id == registration.id)
                .ok_or_else(|| io::Error::other("restart registration missing"))?;
            ensure(
                entry.registration() == &registration && !entry.is_applied(),
                "restart callback changed registration or applied result",
            )?;
            *retained.lock().unwrap() = Some(pending[0].receipt.clone());
            observed
                .acknowledged_pending_before_wire_reply
                .store(true, Ordering::SeqCst);
            if lose_reply {
                loss.store(true, Ordering::SeqCst);
                return Err(io::Error::other(
                    "intentional fixture loss after durable callback acknowledgement",
                ));
            }
            Ok::<_, io::Error>(response)
        }
    });
    let served = http1::Builder::new()
        .keep_alive(false)
        .max_buf_size(32 * 1024)
        .timer(TokioTimer::new())
        .header_read_timeout(PEER_LIMIT)
        .serve_connection(TokioIo::new(tls), service)
        .await;
    ensure(
        if lose_reply {
            served.is_err() && loss_injected.load(Ordering::SeqCst)
        } else {
            served.is_ok()
        },
        "restart callback reply/loss premise failed",
    )?;
    ensure(
        observed.acknowledged_pending_before_wire_reply.load(Ordering::SeqCst)
            && observed.adapter_calls.load(Ordering::SeqCst) == 1
            && verifier.calls.load(Ordering::SeqCst) == 2
            && observed.body_polls_before_auth.load(Ordering::SeqCst) == 0
            && observed.body_bytes.load(Ordering::SeqCst) <= MAX_CALLBACK_BODY_BYTES
            && observed.fenced.load(Ordering::SeqCst)
            && observed.socket_reads.load(Ordering::SeqCst) == observed.socket_reads_at_fence.load(Ordering::SeqCst),
        "restart callback outer fence/authentication proof failed",
    )?;
    let receipt = retained
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| io::Error::other("restart callback had no durable receipt"))?;
    child_record(
        config,
        if lose_reply {
            "b-ack.internal.trogonai.md"
        } else {
            "c-ack.internal.trogonai.md"
        },
        json!({"receipt":receipt, "loss_injected":loss_injected.load(Ordering::SeqCst),
                "body_bytes":observed.body_bytes.load(Ordering::SeqCst), "fenced":true}),
    )?;
    Ok(receipt)
}

async fn verify_applied(store: Arc<DurableJournalStore>, registration: &RegisteredOperation) -> io::Result<()> {
    let inbox = ExternalInbox::new(store.clone(), group(), producer());
    ensure(
        fixed(inbox.pending().await, "applied pending read failed")?.is_empty(),
        "applied result remains pending",
    )?;
    let journal = fixed(Journal::open(store, group()).await, "applied journal read failed")?;
    ensure(
        journal.state().external_operations().len() == 1,
        "operation count changed after restart",
    )?;
    let entry = &journal.state().external_operations()[0];
    ensure(
        entry.registration() == registration && entry.is_applied(),
        "applied operation identity changed",
    )?;
    let checkpoint = journal
        .state()
        .open_turn()
        .ok_or_else(|| io::Error::other("applied interrupted turn missing"))?
        .resume_checkpoint();
    let matches: Vec<_> = checkpoint
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| step.tool_results.iter())
        .filter(|result| result.call == registration.call.id)
        .collect();
    ensure(
        matches.len() == 1
            && matches[0].tool_name == registration.call.name
            && matches[0].output == TEXT
            && matches[0].status == PersistedToolStatus::Success,
        "terminal result was not applied exactly once",
    )
}

async fn retry_and_apply(config: &Value) -> io::Result<()> {
    let receipt = callback_receiver(config, false).await?;
    let store = store_at(config)?;
    let old_deadline = config["prepared"]["claim_deadline"]
        .as_i64()
        .ok_or_else(|| io::Error::other("old claim deadline missing"))?;
    let old = fixed(
        store
            .claim(claim_request("native-composition-worker", None, old_deadline))
            .await,
        "original host claim retry failed",
    )?;
    let now = UnixMillis::from_system_time(SystemClock::new().now())
        .ok_or_else(|| io::Error::other("current claim clock invalid"))?;
    let request = claim_request(
        "restart-apply-worker",
        Some(epoch(number(&config["prepared"], "claim_epoch")?)?),
        now.as_millis() + 60_000,
    );
    let current = fixed(store.claim(request).await, "real predecessor takeover failed")?;
    let inbox = ExternalInbox::new(store.clone(), group(), producer());
    ensure(
        matches!(
            inbox.apply_result(&old, &receipt).await,
            Err(ExternalWorkError::Authority(HandoffError::Fenced))
        ),
        "old process claim must be refused by typed fencing",
    )?;
    let before = fixed(
        store.load(&group(), LoadBounds::default()).await,
        "before-apply native load failed",
    )?;
    fixed(
        inbox.apply_result(&current, &receipt).await,
        "first current application failed",
    )?;
    let first = fixed(
        store.load(&group(), LoadBounds::default()).await,
        "first-apply native load failed",
    )?;
    fixed(
        inbox.apply_result(&current, &receipt).await,
        "exact application retry failed",
    )?;
    let second = fixed(
        store.load(&group(), LoadBounds::default()).await,
        "second-apply native load failed",
    )?;
    ensure(
        fixed(before.cursor.successor(), "apply cursor overflow")? == first.cursor
            && first.cursor == second.cursor
            && first.snapshot == second.snapshot
            && first.events == second.events,
        "application retry appended more than one event",
    )?;
    verify_applied(store, &operation(config)?).await?;
    child_record(
        config,
        "c-done.internal.trogonai.md",
        json!({
            "receipt":receipt, "claim_epoch":current.epoch().get(), "claim_deadline":current.deadline().as_millis(),
            "application_appends":1,
        }),
    )
}

async fn verify_next_process(config: &Value) -> io::Result<()> {
    let store = store_at(config)?;
    let registration = operation(config)?;
    let receipt: ExternalReceipt = fixed(
        serde_json::from_value(config["lost_receipt"].clone()),
        "final receipt invalid",
    )?;
    verify_applied(store.clone(), &registration).await?;
    let deadline = config["current_claim"]["claim_deadline"]
        .as_i64()
        .ok_or_else(|| io::Error::other("current claim deadline missing"))?;
    let claim = fixed(
        store
            .claim(claim_request(
                "restart-apply-worker",
                Some(epoch(number(&config["prepared"], "claim_epoch")?)?),
                deadline,
            ))
            .await,
        "current durable claim retry failed",
    )?;
    ensure(
        claim.epoch().get() == number(&config["current_claim"], "claim_epoch")?,
        "current claim epoch changed",
    )?;
    let inbox = ExternalInbox::new(store.clone(), group(), producer());
    let before = fixed(
        store.load(&group(), LoadBounds::default()).await,
        "final before native load failed",
    )?;
    fixed(
        inbox.apply_result(&claim, &receipt).await,
        "cross-process application retry failed",
    )?;
    let transport = outbound(config, native(config, "outgoing_root")?)?;
    ensure(
        fixed(
            inbox.dispatch(&claim, &registration.id, &transport).await,
            "completed dispatch check failed",
        )? == DispatchState::Completed,
        "completed operation redispatched after restart",
    )?;
    let after = fixed(
        store.load(&group(), LoadBounds::default()).await,
        "final after native load failed",
    )?;
    ensure(
        before.cursor == after.cursor && before.snapshot == after.snapshot && before.events == after.events,
        "final process changed already applied journal",
    )?;
    verify_applied(store, &registration).await?;
    child_record(
        config,
        "d-done.internal.trogonai.md",
        json!({
            "receipt":receipt, "application_appends":0, "dispatch":"completed",
        }),
    )
}

fn receive_config() -> io::Result<Value> {
    let mut prefix = [0_u8; 4];
    fixed(
        std::io::stdin().read_exact(&mut prefix),
        "child input prefix unavailable",
    )?;
    let count = u32::from_be_bytes(prefix) as usize;
    ensure(count <= CONTROL_CAP, "child input cap")?;
    let mut data = vec![0_u8; count];
    fixed(std::io::stdin().read_exact(&mut data), "child input body unavailable")?;
    let config: Value = fixed(serde_json::from_slice(&data), "child input JSON invalid")?;
    ensure(
        number(&config, "expected_pid")? == u64::from(std::process::id()),
        "child process identity mismatch",
    )?;
    ensure(
        text(&config, "source_hash")? == source_hash() && text(&config, "executable_hash")? == executable_hash()?,
        "child source/artifact mismatch",
    )?;
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        ensure(std::env::var_os(name).is_none(), "child proxy environment is not empty")?;
    }
    Ok(config)
}

#[test]
fn native_restart_child_entry() {
    if std::env::var_os(CHILD_MARKER).is_none() {
        return;
    }
    let config = receive_config().expect("owned restart child configuration");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        match text(&config, "phase")? {
            "a" => initial_dispatch(&config).await,
            "b" => {
                let receipt = callback_receiver(&config, true).await?;
                child_record(
                    &config,
                    "b-done.internal.trogonai.md",
                    json!({"receipt":receipt, "applied":false}),
                )
            }
            "c" => retry_and_apply(&config).await,
            "d" => verify_next_process(&config).await,
            _ => Err(io::Error::other("unknown restart child phase")),
        }
    });
    result.expect("owned restart child phase failed");
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    total: usize,
    overflow: bool,
    read_failed: bool,
}

struct Reader {
    state: Arc<Mutex<Output>>,
    handle: Option<thread::JoinHandle<()>>,
}

fn reader(mut pipe: impl Read + Send + 'static) -> io::Result<Reader> {
    let state = Arc::new(Mutex::new(Output::default()));
    let target = state.clone();
    let handle = fixed(
        thread::Builder::new()
            .name("rap-owned-child-output".to_owned())
            .spawn(move || {
                let mut block = [0_u8; 4096];
                loop {
                    match pipe.read(&mut block) {
                        Ok(0) => break,
                        Ok(count) => {
                            let mut output = target.lock().unwrap();
                            output.total = output.total.saturating_add(count);
                            let keep = count.min(STREAM_CAP.saturating_sub(output.bytes.len()));
                            output.bytes.extend_from_slice(&block[..keep]);
                            output.overflow |= keep != count;
                        }
                        Err(_) => {
                            target.lock().unwrap().read_failed = true;
                            break;
                        }
                    }
                }
            }),
        "child output reader unavailable",
    )?;
    Ok(Reader {
        state,
        handle: Some(handle),
    })
}

struct OwnedChild {
    child: Child,
    readers: Vec<Reader>,
    phase: String,
    artifacts: PathBuf,
    started: Instant,
    reaped: bool,
    source_hash: String,
    executable_hash: String,
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        for reader in &mut self.readers {
            if let Some(handle) = reader.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

impl OwnedChild {
    fn spawn(mut config: Value) -> io::Result<Self> {
        let phase = text(&config, "phase")?.to_owned();
        let artifacts = PathBuf::from(text(&config, "artifacts")?);
        let source_hash = text(&config, "source_hash")?.to_owned();
        let executable_hash = text(&config, "executable_hash")?.to_owned();
        let path = fixed(std::env::current_exe(), "parent test executable unavailable")?;
        let mut command = Command::new(path);
        command
            .args(["--exact", CHILD_TEST, "--nocapture", "--test-threads=1"])
            .env(CHILD_MARKER, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            command.env_remove(name);
        }
        let child = fixed(command.spawn(), "owned restart child spawn failed")?;
        let mut owned = Self {
            child,
            readers: Vec::new(),
            phase,
            artifacts,
            started: Instant::now(),
            reaped: false,
            source_hash,
            executable_hash,
        };
        owned.readers.push(reader(
            owned
                .child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("child stdout missing"))?,
        )?);
        owned.readers.push(reader(
            owned
                .child
                .stderr
                .take()
                .ok_or_else(|| io::Error::other("child stderr missing"))?,
        )?);
        config["expected_pid"] = json!(owned.child.id());
        let input = fixed(serde_json::to_vec(&config), "child input encoding failed")?;
        ensure(input.len() <= CONTROL_CAP, "parent child-input cap")?;
        let stdin = owned
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("child stdin missing"))?;
        fixed(
            stdin.write_all(&(input.len() as u32).to_be_bytes()),
            "child input prefix send failed",
        )?;
        fixed(stdin.write_all(&input), "child input send failed")?;
        fixed(stdin.flush(), "child input flush failed")?;
        if owned.phase != "a" {
            owned.child.stdin.take();
        }
        Ok(owned)
    }

    fn check_output(&self) -> io::Result<()> {
        for reader in &self.readers {
            let output = reader.state.lock().unwrap();
            ensure(
                !output.overflow && !output.read_failed,
                "owned child raw output cap/read failure",
            )?;
        }
        Ok(())
    }

    async fn control(&mut self, name: &str) -> io::Result<Value> {
        loop {
            self.check_output()?;
            ensure(
                self.started.elapsed() < RESTART_CHILD_LIMIT,
                "owned child readiness deadline",
            )?;
            let path = self.artifacts.join(name);
            if path.is_file() {
                return self.record(name);
            }
            ensure(
                fixed(self.child.try_wait(), "child status unavailable")?.is_none(),
                "owned child exited before readiness",
            )?;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn record(&self, name: &str) -> io::Result<Value> {
        let value = read_json(&self.artifacts.join(name))?;
        ensure(
            number(&value, "pid")? == u64::from(self.child.id())
                && text(&value, "phase")? == self.phase
                && text(&value, "source_hash")? == self.source_hash
                && text(&value, "executable_hash")? == self.executable_hash,
            "child control source/process binding failed",
        )?;
        Ok(value)
    }

    fn release_dispatch(&mut self) -> io::Result<()> {
        let mut stdin = self
            .child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("dispatch child input closed"))?;
        fixed(stdin.write_all(&[1]), "dispatch child release failed")?;
        fixed(stdin.flush(), "dispatch child release flush failed")
    }

    async fn finish(&mut self, terminate: bool) -> io::Result<Value> {
        if terminate {
            fixed(self.child.kill(), "owned dispatch child termination failed")?;
        }
        let cleanup_started = Instant::now();
        let mut forced = false;
        let status: ExitStatus = loop {
            if let Some(status) = fixed(self.child.try_wait(), "owned child reap status unavailable")? {
                self.reaped = true;
                break status;
            }
            if (terminate && cleanup_started.elapsed() >= PEER_LIMIT)
                || self.started.elapsed() >= RESTART_CHILD_LIMIT
                || self.check_output().is_err()
            {
                forced = true;
                let _ = self.child.kill();
                let status = fixed(self.child.wait(), "owned child forced reap failed")?;
                self.reaped = true;
                break status;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let mut streams = Vec::new();
        for (index, reader) in self.readers.iter_mut().enumerate() {
            let deadline = Instant::now();
            while reader.handle.as_ref().is_some_and(|h| !h.is_finished()) && deadline.elapsed() < PEER_LIMIT {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            ensure(
                reader.handle.as_ref().is_none_or(|handle| handle.is_finished()),
                "child output reader drain deadline",
            )?;
            if let Some(handle) = reader.handle.take() {
                fixed(handle.join(), "child output reader panicked")?;
            }
            let output = reader.state.lock().unwrap();
            let name = format!(
                "{}-{}.internal.trogonai.md",
                self.phase,
                if index == 0 { "stdout" } else { "stderr" }
            );
            let mut file = fixed(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(self.artifacts.join(&name)),
                "child stream custody file unavailable",
            )?;
            fixed(file.write_all(&output.bytes), "child stream custody write failed")?;
            fixed(file.sync_all(), "child stream custody sync failed")?;
            streams.push(json!({"name":name, "sha256":ContentHash::of(&output.bytes).to_string(),
                    "bytes":output.bytes.len(), "total":output.total, "overflow":output.overflow, "read_failed":output.read_failed}));
        }
        let record = json!({"pid":self.child.id(), "phase":self.phase, "exit_code":status.code(),
                "signal":status.signal(), "elapsed_ms":self.started.elapsed().as_millis(),
                "expected_termination":terminate, "forced_cleanup":forced, "reaped":self.reaped,
                "source_hash":self.source_hash, "executable_hash":self.executable_hash, "streams":streams});
        write_json(
            &self
                .artifacts
                .join(format!("{}-process.internal.trogonai.md", self.phase)),
            &record,
        )?;
        self.check_output()?;
        ensure(
            !forced && self.started.elapsed() <= RESTART_CHILD_LIMIT,
            "owned child exceeded its bounded phase",
        )?;
        ensure(
            if terminate {
                status.signal() == Some(9)
            } else {
                status.success()
            },
            "owned child exit did not match expected phase",
        )?;
        Ok(record)
    }
}

fn artifact_directory(directory: &NativeDirectory) -> io::Result<(PathBuf, bool)> {
    let (base, retained) = match std::env::var_os(ARTIFACT_ROOT) {
        Some(path) => (
            fixed(std::fs::canonicalize(path), "retained artifact root unavailable")?,
            true,
        ),
        None => (directory.path.clone(), false),
    };
    let stat = fixed(std::fs::metadata(&base), "artifact root metadata failed")?;
    ensure(
        stat.is_dir() && stat.permissions().mode() & 0o077 == 0,
        "artifact root is not private",
    )?;
    let _admitted = fixed(open_private_dir(&base), "artifact root admission failed")?;
    let path = base.join("native-restart-proof");
    fixed(
        std::fs::DirBuilder::new().mode(0o700).create(&path),
        "fresh artifact child unavailable",
    )?;
    Ok((path, retained))
}

async fn capture_native(store: Arc<DurableJournalStore>, artifacts: &Path, phase: &str) -> io::Result<()> {
    let load = fixed(
        store.load(&group(), LoadBounds::default()).await,
        "native capture load failed",
    )?;
    ensure(load.events.len() <= 128, "fixture native capture event inventory cap")?;
    let mut records = Vec::new();
    let snapshot = load.snapshot.iter().map(|bytes| ("snapshot".to_owned(), bytes));
    let events = load
        .events
        .iter()
        .enumerate()
        .map(|(index, bytes)| (format!("event-{index}"), bytes));
    for (kind, bytes) in snapshot.chain(events) {
        let name = format!("native-{phase}-{kind}.internal.trogonai.md");
        let mut file = fixed(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(artifacts.join(&name)),
            "native capture custody unavailable",
        )?;
        fixed(file.write_all(bytes), "native capture write failed")?;
        fixed(file.sync_all(), "native capture sync failed")?;
        records.push(json!({"name":name, "bytes":bytes.len(), "sha256":ContentHash::of(bytes).to_string()}));
    }
    write_json(
        &artifacts.join(format!("native-{phase}-index.internal.trogonai.md")),
        &json!({
            "epoch":load.cursor.epoch.get(), "sequence":load.cursor.sequence.get(), "records":records,
        }),
    )
}

async fn wire_reply(
    native: NativeHttpTransport,
    url: String,
    credential: SecretBytes,
    body: Vec<u8>,
) -> io::Result<Option<(u16, usize)>> {
    let request = HttpRequest::post_json(url, body)
        .header("authorization", credential.expose_text())
        .unredirected();
    let mut response = match native.send(request).await {
        Ok(response) => response,
        Err(trogonai_harness_host::http::HttpError::Transport {
            possibly_delivered: true,
            ..
        }) => return Ok(None),
        Err(_) => {
            return Err(io::Error::other("callback failed outside intended lost-reply boundary"));
        }
    };
    let mut bytes = 0_usize;
    while let Some(chunk) = response.body.next().await {
        let chunk = fixed(chunk, "callback reply body failed")?;
        ensure(chunk.len() <= 32_usize.saturating_sub(bytes), "callback reply body cap")?;
        bytes += chunk.len();
    }
    Ok(Some((response.status, bytes)))
}

#[test]
fn real_process_restart_preserves_lost_callback_receipt_and_applies_exactly_once() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        assert!(
            std::env::var_os(name).is_none(),
            "fixture must unset proxy variable: {name}"
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
            let directory = NativeDirectory::new();
            let (artifacts, retained) = artifact_directory(&directory).unwrap();
            let executable = executable_hash().unwrap();
            let source = source_hash();
            let manifest_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let consumer_source = manifest_root.join("tests/native_composition.rs");
            let live_source = if consumer_source.is_file() {
                consumer_source
            } else {
                manifest_root.join("tests/fixtures/consumer/tests/native_composition.rs")
            };
            assert_eq!(ContentHash::of(&bounded_file(&live_source, 512 * 1024).unwrap()).to_string(), source);
            let (tls, outgoing_root) = tls_material();
            let standard = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            standard.set_nonblocking(true).unwrap();
            let port = standard.local_addr().unwrap().port();
            let guard_listener = TcpListener::from_std(standard.try_clone().unwrap()).unwrap();
            let listener = TcpListener::from_std(standard).unwrap();
            let base_url = format!("https://127.0.0.1:{port}");
            let invocation_url = format!("{base_url}/invoke");
            let outgoing_credential = fresh_credential();
            let callback_credential = fresh_credential();
            assert!(outgoing_credential != callback_credential);
            let mut config = json!({
                "store":directory.path.to_str().unwrap(), "artifacts":artifacts.to_str().unwrap(),
                "source_hash":source, "executable_hash":executable, "phase":"a",
                "base_url":base_url, "invocation_url":invocation_url, "outgoing_root":outgoing_root,
                "outbound_credential":outgoing_credential.expose(), "callback_credential":callback_credential.expose(),
            });
            let mut children:Vec<OwnedChild> = Vec::new();
            let mut peer:Option<JoinHandle<io::Result<()>>> = None;
            let mut guard:Option<JoinHandle<io::Result<TcpListener>>> = None;
            let mut stop_guard:Option<oneshot::Sender<()>> = None;
            let observed = Arc::new(Observation::default());
            let extra_connections = Arc::new(AtomicUsize::new(0));
            let mut process_records = Vec::new();
            let phase = AssertUnwindSafe(async {
                children.push(OwnedChild::spawn(config.clone())?);
                let prepared = children[0].control("a-prepared.internal.trogonai.md").await?;
                let registration:RegisteredOperation = fixed(serde_json::from_value(prepared["operation"].clone()), "prepared operation invalid")?;
                let callback_url = text(&prepared, "callback_url")?.to_owned();
                callback_address(&callback_url)?;
                let expected = text(&prepared, "wire")?.as_bytes().to_vec();
                ensure(registration.request_digest == digest(&invocation_url, &expected), "prepared digest mismatch")?;
                config["prepared"] = prepared;
                let evidence = Arc::new(Evidence {
                    operation:registration.clone(), base_url:base_url.clone(), invocation_url:invocation_url.clone(),
                    callback_url:callback_url.clone(), accepted:Mutex::new(None), queries:AtomicUsize::new(0),
                });
                let manifest = fixed(serde_json::to_vec(&json!({
                    "name":"native-status-tools", "endpoint":invocation_url,
                    "tools":[{"name":"read_status", "description":"Read one status",
                        "inputSchema":{"type":"object","properties":{"resource":{"type":"string"}},
                            "required":["resource"],"additionalProperties":false}}]
                })), "restart manifest encode failed")?;
                ensure(manifest.len() <= MAX_TOOLSET_BYTES, "restart discovery cap")?;
                peer = Some(tokio::spawn(serve_outgoing(listener, tls, OutgoingPeer {
                    store: directory.store(),
                    evidence,
                    authorization: SecretBytes::new(outgoing_credential.expose().to_vec()),
                    expected,
                    manifest,
                    observed: observed.clone(),
                })));
                children[0].release_dispatch()?;
                let initial = children[0].control("a-ready.internal.trogonai.md").await?;
                ensure(text(&initial, "dispatch")? == "indeterminate", "initial uncertainty witness missing")?;
                process_records.push(children[0].finish(true).await?);
                let joined = drain(peer.take().unwrap()).await;
                ensure(!joined.0, "initial owned outgoing peer did not drain")?;
                joined.1?;
                let (stop, mut stopped) = oneshot::channel();
                stop_guard = Some(stop);
                let extras = extra_connections.clone();
                guard = Some(tokio::spawn(async move {
                    loop {
                        let accepted = tokio::select! {
                            _ = &mut stopped => None,
                            accepted = tokio::time::timeout(PEER_LIMIT, guard_listener.accept()) => Some(accepted),
                        };
                        let Some(accepted) = accepted else { return Ok(guard_listener); };
                        match accepted {
                            Ok(Ok((socket, _))) => {
                                extras.fetch_add(1, Ordering::SeqCst);
                                drop(socket);
                                ensure(extras.load(Ordering::SeqCst) <= 8, "unexpected reconnect cap")?;
                            }
                            Ok(Err(_)) => return Err(io::Error::other("reconnect guard accept failed")),
                            Err(_) => {}
                        }
                    }
                }));
                ensure(fixed(ExternalInbox::new(directory.store(), group(), producer()).dispatch_status(&registration.id).await,
                    "post-termination native status read failed")? == DispatchState::Indeterminate,
                    "process termination changed retained uncertainty")?;
                capture_native(directory.store(), &artifacts, "a").await?;
                let callback_body = fixed(serde_json::to_vec(&json!({
                    "type":"tool_result", "group_id":group().as_str(), "id":registration.id.as_str(),
                    "call_id":registration.call.id.as_str(), "text":TEXT,
                })), "restart callback encode failed")?;
                ensure(callback_body.len() <= MAX_CALLBACK_BODY_BYTES, "restart callback body cap")?;
                config["phase"] = json!("b");
                children.push(OwnedChild::spawn(config.clone())?);
                let ready = children[1].control("b-ready.internal.trogonai.md").await?;
                let native = fixed(NativeHttpTransport::with_admitted_roots(RESTART_HTTP_LIMIT,
                    AdmittedTlsRoots::admitted(vec![bytes(&ready, "root")?])), "lost-ack client TLS failed")?;
                let reply = fixed(tokio::time::timeout(RESTART_CLIENT_LIMIT, wire_reply(native, callback_url.clone(),
                    SecretBytes::new(callback_credential.expose().to_vec()), callback_body.clone())).await,
                    "lost callback reply deadline")??;
                ensure(reply.is_none(), "intentional lost callback reply unexpectedly reached the client")?;
                process_records.push(children[1].finish(false).await?);
                let done = children[1].record("b-done.internal.trogonai.md")?;
                ensure(number(&done, "pid")? == u64::from(children[1].child.id()), "lost-ack child identity mismatch")?;
                let receipt:ExternalReceipt = fixed(serde_json::from_value(done["receipt"].clone()), "lost-ack receipt malformed")?;
                let pending = fixed(ExternalInbox::new(directory.store(), group(), producer()).pending().await,
                    "post-lost-ack native pending read failed")?;
                ensure(pending.len() == 1 && pending[0].receipt == receipt, "lost acknowledgement discarded durable receipt")?;
                capture_native(directory.store(), &artifacts, "b").await?;
                config["lost_receipt"] = done["receipt"].clone();
                config["phase"] = json!("c");
                children.push(OwnedChild::spawn(config.clone())?);
                let ready = children[2].control("c-ready.internal.trogonai.md").await?;
                let native = fixed(NativeHttpTransport::with_admitted_roots(RESTART_HTTP_LIMIT,
                    AdmittedTlsRoots::admitted(vec![bytes(&ready, "root")?])), "retry client TLS failed")?;
                let reply = fixed(tokio::time::timeout(RESTART_CLIENT_LIMIT, wire_reply(native, callback_url,
                    SecretBytes::new(callback_credential.expose().to_vec()), callback_body)).await,
                    "exact callback retry deadline")??;
                ensure(reply == Some((200, 0)), "exact callback retry did not acknowledge the original receipt")?;
                process_records.push(children[2].finish(false).await?);
                let done = children[2].record("c-done.internal.trogonai.md")?;
                ensure(done["receipt"] == config["lost_receipt"] && number(&done, "application_appends")? == 1,
                    "retry application receipt/appends mismatch")?;
                capture_native(directory.store(), &artifacts, "c").await?;
                config["current_claim"] = done;
                config["phase"] = json!("d");
                children.push(OwnedChild::spawn(config.clone())?);
                process_records.push(children[3].finish(false).await?);
                let done = children[3].record("d-done.internal.trogonai.md")?;
                ensure(done["receipt"] == config["lost_receipt"]
                    && number(&done, "application_appends")? == 0 && text(&done, "dispatch")? == "completed",
                    "final process duplicated application or dispatch")?;
                verify_applied(directory.store(), &registration).await?;
                capture_native(directory.store(), &artifacts, "d").await?;
                ensure(executable_hash()? == executable && source_hash() == source
                    && ContentHash::of(&bounded_file(&live_source, 512 * 1024)?).to_string() == source,
                    "parent source/artifact changed during process experiment")?;
                Ok::<_, io::Error>(())
            }).catch_unwind().await;
            let mut cleanup_ok = true;
            for child in &mut children {
                if !child.reaped {
                    cleanup_ok &= child.finish(true).await.is_ok();
                }
            }
            if let Some(stop) = stop_guard.take() { let _ = stop.send(()); }
            if let Some(task) = peer.take() {
                let joined = drain(task).await;
                cleanup_ok &= !joined.0 && joined.1.is_ok();
            }
            let all_children_reaped_before_guard_drain = children.len() == 4 && children.iter().all(|child| child.reaped);
            let mut guard_joined = false;
            let mut backlog_would_block = false;
            let mut listener_closed_after_drain = false;
            let mut backlog_connections = 0_usize;
            if let Some(mut task) = guard.take() {
                match tokio::time::timeout(PEER_LIMIT, &mut task).await {
                    Ok(Ok(Ok(listener))) => {
                        guard_joined = true;
                        match listener.into_std() {
                            Ok(listener) => {
                                let started = Instant::now();
                                loop {
                                    if started.elapsed() >= PEER_LIMIT || backlog_connections > 8 {
                                        cleanup_ok = false;
                                        break;
                                    }
                                    match listener.accept() {
                                        Ok((socket, _)) => {
                                            extra_connections.fetch_add(1, Ordering::SeqCst);
                                            backlog_connections += 1;
                                            drop(socket);
                                        }
                                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                            backlog_would_block = true;
                                            break;
                                        }
                                        Err(_) => { cleanup_ok = false; break; }
                                    }
                                }
                                drop(listener);
                                listener_closed_after_drain = true;
                            }
                            Err(_) => { cleanup_ok = false; }
                        }
                    }
                    Ok(_) => { cleanup_ok = false; }
                    Err(_) => {
                        task.abort();
                        let _ = task.await;
                        cleanup_ok = false;
                    }
                }
            }
            cleanup_ok &= all_children_reaped_before_guard_drain && guard_joined
                && backlog_would_block && listener_closed_after_drain;
            let pids:std::collections::BTreeSet<_> = children.iter().map(|child| child.child.id()).collect();
            let causal_complete = matches!(&phase, Ok(Ok(()))) && cleanup_ok
                && children.len() == 4 && pids.len() == 4 && children.iter().all(|child| child.reaped)
                && observed.discovery.load(Ordering::SeqCst) == 1
                && observed.invocations.load(Ordering::SeqCst) == 1
                && observed.attempted_before_post.load(Ordering::SeqCst)
                && extra_connections.load(Ordering::SeqCst) == 0;
            let mut proof_files = std::collections::BTreeMap::new();
            for entry in std::fs::read_dir(&artifacts).unwrap() {
                let path = entry.unwrap().path();
                let metadata = std::fs::metadata(&path).unwrap();
                assert!(metadata.is_file() && metadata.len() <= 8 * 1024 * 1024);
                proof_files.insert(path.file_name().unwrap().to_string_lossy().into_owned(), json!({
                    "bytes":metadata.len(), "mode":metadata.permissions().mode() & 0o777,
                    "sha256":ContentHash::of(&bounded_file(&path, 8 * 1024 * 1024).unwrap()).to_string(),
                }));
            }
            let proof = json!({
                "state":if causal_complete { "PROCESS_ACCEPTANCE_COMPLETE" } else { "FAILED" },
                "retained_artifacts":retained, "processes":process_records, "child_count":children.len(),
                "distinct_child_pids":pids.len(), "all_children_reaped":children.iter().all(|child| child.reaped),
                "cleanup_ok":cleanup_ok, "source_hash":source, "executable_hash":executable,
                "discovery_requests":observed.discovery.load(Ordering::SeqCst),
                "invocations":observed.invocations.load(Ordering::SeqCst),
                "attempted_before_post":observed.attempted_before_post.load(Ordering::SeqCst),
                "extra_outbound_connections":extra_connections.load(Ordering::SeqCst),
                "reconnect_quiescence":{
                    "all_children_reaped_before_guard_drain":all_children_reaped_before_guard_drain,
                    "guard_joined":guard_joined, "backlog_connections":backlog_connections,
                    "would_block_observed":backlog_would_block,
                    "listener_closed_after_drain":listener_closed_after_drain,
                },
                "proof_files":proof_files,
            });
            write_json(&artifacts.join("parent-process-proof.internal.trogonai.md"), &proof).unwrap();
            assert!(
                cleanup_ok,
                "every owned child and peer must be reaped before product assertions; phase_ok={} phase_panicked={} phase_io_error={:?} children={} distinct_children={} reaped_children={} before_guard_drain={} guard_joined={} backlog_would_block={} listener_closed={} backlog_connections={}",
                matches!(&phase, Ok(Ok(()))),
                phase.is_err(),
                match &phase {
                    Ok(Err(error)) => Some(error),
                    _ => None,
                },
                children.len(),
                pids.len(),
                children.iter().filter(|child| child.reaped).count(),
                all_children_reaped_before_guard_drain,
                guard_joined,
                backlog_would_block,
                listener_closed_after_drain,
                backlog_connections,
            );
            phase.unwrap_or_else(|_| panic!("process experiment panicked after owned cleanup")).expect("cross-process fixture phase failed");
            assert_eq!(children.len(), 4);
            assert_eq!(pids.len(), 4);
            assert!(children.iter().all(|child| child.reaped));
            assert_eq!(observed.discovery.load(Ordering::SeqCst), 1);
            assert_eq!(observed.invocations.load(Ordering::SeqCst), 1);
            assert!(observed.attempted_before_post.load(Ordering::SeqCst));
            assert_eq!(extra_connections.load(Ordering::SeqCst), 0);
        });
}
