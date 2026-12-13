use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{
    DeliveryId, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalOperationId, ExternalReceipt,
    ExternalTransport, ExternalTransportError, ExternalWorkError, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::JournalToolResult;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_types::{ContentHash, PersistedToolStatus, ToolCall, ToolCallId, ToolName};
const FRAME_BYTES: usize = 16 * 1024;
const WAIT: Duration = Duration::from_secs(10);
const IPC_WAIT: Duration = Duration::from_secs(3);
static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
pub const RESULT: &str = "independent service original exact result";
pub fn journal_id() -> trogonai_harness_host::journal::JournalId {
    trogonai_harness_host::journal::JournalId::new("process-dispatch").expect("fixture journal")
}

pub fn producer() -> ProducerId {
    ProducerId::new("controlled-process-service").expect("fixture producer")
}

pub fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("record-operation").expect("fixture operation"),
        call: ToolCall::local(
            ToolCallId::new("record-call").expect("fixture call"),
            ToolName::new("record_value").expect("fixture tool"),
            r#"{"value":"original"}"#.to_owned(),
        ),
        request_digest: ContentHash::of(b"controlled local service: record original value"),
    }
}

pub fn completion(text: &str) -> JournalToolResult {
    let call = operation().call;
    JournalToolResult::new(
        call.id,
        call.name,
        PersistedToolStatus::Success,
        text.to_owned(),
        Vec::new(),
    )
}

pub fn native_store(root: &Path) -> Arc<DurableJournalStore> {
    Arc::new(
        DurableJournalStore::new(
            PrivateStore::new(open_private_dir(&root.join("local")).expect("admitted native store")),
            Arc::new(FixedClock::new()),
            Arc::new(BlockingTimer),
            CancelToken::new(),
            DurableJournalLimits::default(),
        )
        .expect("bounded native store"),
    )
}

fn write_json(path: &Path, value: &Value) {
    let bytes = serde_json::to_vec(value).expect("fixture JSON");
    assert!(bytes.len() <= FRAME_BYTES);
    let temporary = path.with_extension("next");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .expect("fresh private fixture file");
    file.write_all(&bytes).expect("complete fixture write");
    file.sync_all().expect("durable fixture file");
    drop(file);
    fs::rename(temporary, path).expect("atomic fixture publication");
    File::open(path.parent().expect("fixture directory"))
        .expect("fixture directory handle")
        .sync_all()
        .expect("durable fixture namespace");
}

fn read_json(path: &Path) -> Value {
    let mut bytes = Vec::new();
    File::open(path)
        .expect("fixture input")
        .take(FRAME_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .expect("bounded fixture read");
    assert!(bytes.len() <= FRAME_BYTES);
    serde_json::from_slice(&bytes).expect("valid fixture JSON")
}

fn wait_for(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "bounded wait expired: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ipc_write(stream: &mut UnixStream, bytes: &[u8]) -> std::io::Result<()> {
    let deadline = Instant::now() + IPC_WAIT;
    let mut remaining = bytes;
    while !remaining.is_empty() {
        assert!(Instant::now() < deadline, "bounded IPC write deadline");
        match stream.write(remaining) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(written) => remaining = &remaining[written..],
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn ipc_read(stream: &mut UnixStream) -> Vec<u8> {
    let deadline = Instant::now() + IPC_WAIT;
    let mut bytes = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        assert!(Instant::now() < deadline, "bounded IPC read deadline");
        match stream.read(&mut chunk) {
            Ok(0) => return bytes,
            Ok(read) => {
                assert!(bytes.len() + read <= FRAME_BYTES, "bounded IPC frame");
                bytes.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => panic!("owned IPC read: {error}"),
        }
    }
}

fn rpc(root: &Path, request: &Value) -> Value {
    let bytes = serde_json::to_vec(request).expect("bounded IPC request");
    assert!(bytes.len() <= FRAME_BYTES);
    let mut stream = UnixStream::connect(root.join("service").join("s")).expect("owned service socket");
    stream.set_nonblocking(true).expect("deadline-driven owned IPC");
    ipc_write(&mut stream, &bytes).expect("actual process request");
    stream
        .shutdown(std::net::Shutdown::Write)
        .expect("complete request frame");
    let response = ipc_read(&mut stream);
    serde_json::from_slice(&response).expect("controlled service response")
}

fn service_acceptance(response: Value) -> Result<ExternalAcceptance, ExternalTransportError> {
    match response["kind"].as_str().expect("service classification") {
        "accepted" => Ok(serde_json::from_value(response["acceptance"].clone()).expect("exact service receipt")),
        "conflict" => Err(ExternalTransportError::Conflict),
        _ => Err(ExternalTransportError::Indeterminate),
    }
}

pub struct ManagedChild {
    child: Child,
    log: PathBuf,
    reaped: bool,
}

impl ManagedChild {
    pub fn spawn(root: &Path, test: &str, configuration: Option<&Path>, name: &str) -> Self {
        let log = root.join(format!("{name}.log"));
        let output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&log)
            .expect("owned child log");
        let mut command = Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--ignored", "--exact", test, "--nocapture", "--test-threads=1"])
            .env_clear()
            .env("TROGONAI_AGENT_DISPATCH_PROCESS_ROOT", root)
            .env("RUST_BACKTRACE", "0")
            .stdout(Stdio::from(output.try_clone().expect("child log handle")))
            .stderr(Stdio::from(output));
        if let Some(configuration) = configuration {
            command.env("TROGONAI_AGENT_DISPATCH_PROCESS_CONFIG", configuration);
        }
        let child = command.spawn().expect("owned test subprocess");
        Self {
            child,
            log,
            reaped: false,
        }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn kill_and_reap(&mut self) {
        assert!(
            self.child.try_wait().expect("owned child state").is_none(),
            "client must still be paused before forced loss: {}",
            self.log.display()
        );
        self.child.kill().expect("SIGKILL only the owned client");
        let status = self.child.wait().expect("reap killed client");
        self.reaped = true;
        assert_eq!(
            status.signal(),
            Some(9),
            "the selected boundary must have actual abrupt process loss"
        );
    }

    pub fn wait_success(&mut self) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().expect("owned child status") {
                self.reaped = true;
                let mut output = String::new();
                File::open(&self.log)
                    .expect("child log")
                    .take(128 * 1024)
                    .read_to_string(&mut output)
                    .expect("bounded child diagnostics");
                assert!(status.success(), "owned child failed {status}: {output}");
                return;
            }
            assert!(
                Instant::now() < deadline,
                "child exceeded bounded lifetime: {}",
                self.log.display()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if !self.reaped {
            match self.child.try_wait() {
                Ok(Some(_)) => self.reaped = true,
                _ => {
                    if let Err(error) = self.child.kill() {
                        eprintln!("owned test child kill: {error}");
                    }
                    if let Err(error) = self.child.wait() {
                        eprintln!("owned test child reap: {error}");
                    }
                    self.reaped = true;
                }
            }
        }
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The re-executed helper process receives its fixture paths from the parent through environment variables."
    )
)]
pub fn service_helper() {
    let root = PathBuf::from(std::env::var_os("TROGONAI_AGENT_DISPATCH_PROCESS_ROOT").expect("owned service root"));
    let mode = read_json(&root.join("service-config.json"))["mode"]
        .as_str()
        .expect("service profile")
        .to_owned();
    let namespace = root.join("service");
    let path = namespace.join("table.json");
    let mut table = if path.exists() {
        read_json(&path)
    } else {
        json!({"version":1,"dispatches":0,"lookups":0,"effects":0,"operations":{}})
    };
    assert_eq!(table["version"], json!(1));
    write_json(&path, &table);
    let socket = namespace.join("s");
    if socket.exists() {
        fs::remove_file(&socket).expect("replace reaped service socket");
    }
    let listener = UnixListener::bind(&socket).expect("owned bounded local IPC listener");
    listener.set_nonblocking(true).expect("bounded service wait");
    write_json(&root.join("service-ready.json"), &json!({"pid":std::process::id()}));
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut requests = 0;
    loop {
        assert!(Instant::now() < deadline, "owned service lifetime bound");
        let (mut stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(error) => panic!("owned service accept: {error}"),
        };
        requests += 1;
        assert!(requests <= 32, "bounded fixture request count");
        stream.set_nonblocking(true).expect("deadline-driven accepted IPC");
        let bytes = ipc_read(&mut stream);
        let request: Value = serde_json::from_slice(&bytes).expect("one owned JSON request");
        let kind = request["kind"].as_str().expect("request kind");
        let response = match kind {
            "shutdown" => json!({"kind":"stopped"}),
            "inspect" => json!({"kind":"table","table":table}),
            "dispatch" | "lookup" => {
                assert_eq!(
                    request["producer"],
                    serde_json::to_value(producer()).expect("producer JSON")
                );
                let operation: RegisteredOperation =
                    serde_json::from_value(request["operation"].clone()).expect("exact admitted operation");
                let key = operation.id.as_str();
                let previous = table["operations"].get(key).cloned();
                let field = if kind == "dispatch" { "dispatches" } else { "lookups" };
                table[field] = json!(table[field].as_u64().expect("service count") + 1);
                let response = if previous
                    .as_ref()
                    .is_some_and(|entry| entry["registration"] != request["operation"])
                {
                    json!({"kind":"conflict"})
                } else if kind == "lookup" && mode == "unknown-non-idempotent" {
                    json!({"kind":"unknown"})
                } else if kind == "lookup" {
                    match previous {
                        Some(entry) => json!({"kind":"accepted","acceptance":entry["acceptance"]}),
                        None => json!({"kind":"absent"}),
                    }
                } else if mode == "idempotent" && previous.is_some() {
                    json!({"kind":"accepted","acceptance":previous.expect("existing exact request")["acceptance"]})
                } else {
                    assert!(
                        previous.is_some() || table["operations"].as_object().expect("service operations").len() < 4
                    );
                    table["effects"] = json!(table["effects"].as_u64().expect("effect count") + 1);
                    let acceptance = ExternalAcceptance {
                        producer: producer(),
                        operation: operation.id.clone(),
                        request_digest: operation.request_digest,
                        id: ExternalAcceptanceId::new(format!("accepted-{}", operation.id.as_str()))
                            .expect("bounded service receipt"),
                    };
                    table["operations"][key] = json!({"registration":operation,"acceptance":acceptance});
                    json!({"kind":"accepted","acceptance":acceptance})
                };
                write_json(&path, &table);
                response
            }
            _ => panic!("unknown fixture request"),
        };
        let bytes = serde_json::to_vec(&response).expect("bounded service reply");
        assert!(bytes.len() <= FRAME_BYTES);
        if let Err(error) = ipc_write(&mut stream, &bytes) {
            assert!(
                request["hold_reply"] == json!(true)
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                    ),
                "only the deliberately killed reply receiver may disappear: {error}"
            );
        }
        let _ = stream.shutdown(std::net::Shutdown::Write);
        if kind == "shutdown" {
            return;
        }
    }
}

#[derive(Clone)]
pub struct Transport {
    pub root: PathBuf,
    pub producer: ProducerId,
}
#[async_trait(?Send)]
impl ExternalTransport for Transport {
    fn producer(&self) -> &ProducerId {
        &self.producer
    }
    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        service_acceptance(rpc(
            &self.root,
            &json!({"kind":"dispatch","producer":self.producer,"operation":operation,"hold_reply":false}),
        ))
    }
    async fn lookup(&self, _: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        panic!("acknowledged E1 never reconciles or redispatches")
    }
}
pub struct Fixture {
    pub root: PathBuf,
    service: Option<ManagedChild>,
}
impl Fixture {
    pub fn new() -> Self {
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        let root = loop {
            let p = parent.join(format!(
                "e1.{}.{}",
                std::process::id(),
                NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::DirBuilder::new().mode(0o700).create(&p) {
                Ok(()) => break p,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("private E1 directory: {e}"),
            }
        };
        for name in ["local", "service"] {
            fs::DirBuilder::new().mode(0o700).create(root.join(name)).unwrap();
        }
        write_json(&root.join("service-config.json"), &json!({"mode":"idempotent"}));
        let child = ManagedChild::spawn(&root, "controlled_service_process", None, "service");
        wait_for(|| root.join("service-ready.json").exists(), "service readiness");
        assert_eq!(read_json(&root.join("service-ready.json"))["pid"], json!(child.id()));
        Self {
            root,
            service: Some(child),
        }
    }
    pub fn store(&self) -> Arc<DurableJournalStore> {
        native_store(&self.root)
    }
    pub fn transport(&self) -> Transport {
        Transport {
            root: self.root.clone(),
            producer: producer(),
        }
    }
    pub fn table(&self) -> Value {
        rpc(&self.root, &json!({"kind":"inspect"}))["table"].clone()
    }
    pub fn callback(&self, kill: bool) -> ManagedChild {
        let config = self.root.join("callback-config.json");
        write_json(&config, &json!({"kill":kill}));
        ManagedChild::spawn(&self.root, "callback_acceptor_process", Some(&config), "acceptor")
    }
    pub fn ack(&self) -> ExternalReceipt {
        let path = self.root.join("callback-ack.json");
        wait_for(|| path.exists(), "durable callback ACK");
        let value = read_json(&path);
        assert_ne!(value["pid"], json!(std::process::id()));
        assert_eq!(value["unknown_refused"], json!(true));
        serde_json::from_value(value["receipt"].clone()).unwrap()
    }
    pub fn stop_service(&mut self) {
        if let Some(mut service) = self.service.take() {
            assert_eq!(rpc(&self.root, &json!({"kind":"shutdown"}))["kind"], json!("stopped"));
            service.wait_success();
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.service.take());
        fs::remove_dir_all(&self.root).unwrap();
    }
}
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The re-executed helper process receives its fixture paths from the parent through environment variables."
    )
)]
pub fn callback_helper() {
    let root = PathBuf::from(std::env::var_os("TROGONAI_AGENT_DISPATCH_PROCESS_ROOT").unwrap());
    let config = read_json(Path::new(
        &std::env::var_os("TROGONAI_AGENT_DISPATCH_PROCESS_CONFIG").unwrap(),
    ));
    block_on(async {
        let inbox = ExternalInbox::new(native_store(&root), journal_id(), producer());
        assert!(inbox.pending().await.unwrap().is_empty());
        assert_eq!(
            inbox
                .accept(
                    &ExternalOperationId::new("never-admitted").unwrap(),
                    DeliveryId::new("unknown").unwrap(),
                    completion(RESULT)
                )
                .await,
            Err(ExternalWorkError::UnknownOperation)
        );
        let receipt = inbox
            .accept(
                &operation().id,
                DeliveryId::new("actual-E1-result").unwrap(),
                completion(RESULT),
            )
            .await
            .unwrap();
        assert_eq!(
            inbox
                .accept(
                    &operation().id,
                    DeliveryId::new("actual-E1-result").unwrap(),
                    completion(RESULT)
                )
                .await
                .unwrap(),
            receipt
        );
        write_json(
            &root.join("callback-ack.json"),
            &json!({"pid":std::process::id(),"unknown_refused":true,"receipt":receipt}),
        );
    });
    if config["kill"] == json!(true) {
        loop {
            std::thread::park();
        }
    }
}

/// Asserts the recovery note rides beside the tool result as its own user
/// message (#2650), not inside the result.
pub fn assert_note_follows_result(messages: &[trogonai_harness_types::chat::Message], note: &str) {
    use trogonai_harness_types::chat::Message;
    let result_at = messages
        .iter()
        .position(|message| matches!(message, Message::ToolResult { .. }))
        .expect("the result is sent");
    assert!(
        matches!(
            messages.get(result_at + 1),
            Some(Message::User { content, .. }) if content == note
        ),
        "the recovery note rides beside the result as its own user message"
    );
}
