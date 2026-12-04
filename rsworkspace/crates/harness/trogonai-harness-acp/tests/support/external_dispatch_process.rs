use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::num::NonZeroU64;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{
    DeliveryId, DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalOperationId,
    ExternalTransport, ExternalTransportError, ExternalWorkError, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress, JournalToolResult};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Timer};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_types::{ContentHash, PersistedToolStatus, ToolCall, ToolCallId, ToolName, UnixMillis};

const FRAME_BYTES: usize = 16 * 1024;
const WAIT: Duration = Duration::from_secs(10);
const IPC_WAIT: Duration = Duration::from_secs(3);
static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    None,
    IntentBeforeSend,
    AttemptedBeforeSend,
    RemoteAcceptanceBeforeReply,
    ReplyBeforeLocalReceipt,
    AcceptedResultBeforeApplication,
}

impl Boundary {
    pub const CRASHES: [Self; 5] = [
        Self::IntentBeforeSend,
        Self::AttemptedBeforeSend,
        Self::RemoteAcceptanceBeforeReply,
        Self::ReplyBeforeLocalReceipt,
        Self::AcceptedResultBeforeApplication,
    ];

    pub const fn stage(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::IntentBeforeSend => "intent-before-send",
            Self::AttemptedBeforeSend => "attempted-before-send",
            Self::RemoteAcceptanceBeforeReply => "remote-acceptance-before-reply",
            Self::ReplyBeforeLocalReceipt => "reply-before-local-receipt",
            Self::AcceptedResultBeforeApplication => "accepted-result-before-application",
        }
    }

    fn parse(value: &str) -> Self {
        std::iter::once(Self::None)
            .chain(Self::CRASHES)
            .find(|boundary| boundary.stage() == value)
            .expect("known bounded fault boundary")
    }
}

#[derive(Clone, Copy)]
pub enum ServiceMode {
    Idempotent,
    UnknownNonIdempotent,
}

impl ServiceMode {
    fn name(self) -> &'static str {
        match self {
            Self::Idempotent => "idempotent",
            Self::UnknownNonIdempotent => "unknown-non-idempotent",
        }
    }
}

pub fn journal_id() -> JournalId {
    JournalId::new("process-dispatch").expect("fixture journal")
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

fn completion(text: &str) -> JournalToolResult {
    let call = operation().call;
    JournalToolResult::new(
        call.id,
        call.name,
        PersistedToolStatus::Success,
        text.to_owned(),
        Vec::new(),
    )
}

pub fn claim_request(worker: &str, predecessor: Option<u64>) -> ClaimRequest {
    ClaimRequest {
        journal_id: journal_id(),
        worker: WorkerId::new(worker).expect("host worker identity"),
        predecessor: predecessor
            .map(|epoch| JournalEpoch::new(NonZeroU64::new(epoch).expect("confirmed nonzero predecessor"))),
        deadline: UnixMillis::new(60_000),
        recovery_limit: RecoveryLimit::new(8).expect("bounded recovery claims"),
    }
}

fn native_store(root: &Path) -> Arc<DurableJournalStore> {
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

fn stage(root: &Path, client: &str, name: &str, epoch: u64) {
    write_json(
        &root.join(format!("stage-{client}.json")),
        &json!({"stage":name,"writer_pid":std::process::id(),"epoch":epoch}),
    );
}

async fn pause_client(root: &Path, client: &str, name: &str, epoch: u64) {
    stage(root, client, name, epoch);
    wait_client_release(root, client, name).await;
}

async fn wait_client_release(root: &Path, client: &str, name: &str) {
    let deadline = Instant::now() + WAIT;
    while !root.join(format!("release-{client}")).exists() {
        assert!(
            Instant::now() < deadline,
            "parent must release or kill the owned client at {name}"
        );
        BlockingTimer.sleep(Duration::from_millis(10)).await;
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

struct IpcTransport {
    root: PathBuf,
    client: String,
    boundary: Boundary,
    producer: ProducerId,
    epoch: u64,
}

impl IpcTransport {
    fn new(root: &Path, client: &str, boundary: Boundary, epoch: u64) -> Self {
        Self {
            root: root.to_owned(),
            client: client.to_owned(),
            boundary,
            producer: producer(),
            epoch,
        }
    }
}

#[async_trait(?Send)]
impl ExternalTransport for IpcTransport {
    fn producer(&self) -> &ProducerId {
        &self.producer
    }

    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        if self.boundary == Boundary::AttemptedBeforeSend {
            pause_client(&self.root, &self.client, self.boundary.stage(), self.epoch).await;
        }
        let response = rpc(
            &self.root,
            &json!({"kind":"dispatch","producer":self.producer,"operation":operation,"client":self.client,"epoch":self.epoch,"hold_reply":self.boundary == Boundary::RemoteAcceptanceBeforeReply}),
        );
        let result = service_acceptance(response);
        if self.boundary == Boundary::ReplyBeforeLocalReceipt {
            assert!(
                result.is_ok(),
                "receipt must have crossed the process boundary before local persistence is paused"
            );
            pause_client(&self.root, &self.client, self.boundary.stage(), self.epoch).await;
        }
        result
    }

    async fn lookup(&self, operation: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        let response = rpc(
            &self.root,
            &json!({"kind":"lookup","producer":self.producer,"operation":operation}),
        );
        match response["kind"].as_str().expect("lookup classification") {
            "accepted" => service_acceptance(response).map(ExternalLookup::Accepted),
            "absent" => Ok(ExternalLookup::Absent),
            "unknown" => Ok(ExternalLookup::Unknown),
            "conflict" => Err(ExternalTransportError::Conflict),
            _ => Err(ExternalTransportError::Indeterminate),
        }
    }
}

pub struct ManagedChild {
    child: Child,
    log: PathBuf,
    reaped: bool,
}

impl ManagedChild {
    fn spawn(root: &Path, test: &str, configuration: Option<&Path>, name: &str) -> Self {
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

pub struct Fixture {
    root: PathBuf,
    service: Option<ManagedChild>,
    service_serial: usize,
}

impl Fixture {
    pub fn new(mode: ServiceMode) -> Self {
        let parent = fs::canonicalize(std::env::temp_dir()).expect("temporary fixture root");
        let root = loop {
            let serial = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("f3.{}.{serial}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("owned process fixture: {error}"),
            }
        };
        for child in ["local", "service"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(child))
                .expect("private fixture namespace");
        }
        write_json(&root.join("service-config.json"), &json!({"mode":mode.name()}));
        let mut fixture = Self {
            root,
            service: None,
            service_serial: 0,
        };
        fixture.start_service();
        fixture
    }

    fn start_service(&mut self) {
        let ready = self.root.join("service-ready.json");
        if ready.exists() {
            fs::remove_file(&ready).expect("replace owned readiness marker");
        }
        let name = format!("service-{}", self.service_serial);
        self.service_serial += 1;
        self.service = Some(ManagedChild::spawn(
            &self.root,
            "controlled_service_process",
            None,
            &name,
        ));
        wait_for(|| ready.exists(), "service readiness");
        assert_eq!(
            read_json(&ready)["pid"],
            json!(self.service.as_ref().expect("service child").id())
        );
    }

    pub fn client(&self, name: &str, action: &str, boundary: Boundary, predecessor: Option<u64>) -> ManagedChild {
        let configuration = self.root.join(format!("client-{name}.json"));
        write_json(
            &configuration,
            &json!({"name":name,"action":action,"boundary":boundary.stage(),"predecessor":predecessor}),
        );
        ManagedChild::spawn(
            &self.root,
            "durable_client_process",
            Some(&configuration),
            &format!("client-{name}"),
        )
    }

    pub fn wait_stage(&self, client: &str, expected: &str) {
        let path = self.root.join(format!("stage-{client}.json"));
        wait_for(|| path.exists(), expected);
        assert_eq!(read_json(&path)["stage"], json!(expected));
    }

    pub fn stage_epoch(&self, client: &str) -> u64 {
        read_json(&self.root.join(format!("stage-{client}.json")))["epoch"]
            .as_u64()
            .expect("actual source receipt epoch in the owned process handshake")
    }

    pub fn release_client(&self, client: &str) {
        File::create(self.root.join(format!("release-{client}"))).expect("release owned client gate");
    }
    pub fn release_service_reply(&self) {
        File::create(self.root.join("release-service-reply")).expect("release owned service response");
    }
    pub fn store(&self) -> Arc<DurableJournalStore> {
        native_store(&self.root)
    }
    pub fn inbox(&self) -> ExternalInbox {
        ExternalInbox::new(self.store(), journal_id(), producer())
    }
    pub fn epoch(&self) -> u64 {
        block_on(self.store().load(&journal_id(), LoadBounds::default()))
            .expect("actual durable epoch")
            .cursor
            .epoch
            .get()
    }
    pub fn dispatch_state(&self) -> DispatchState {
        block_on(self.inbox().dispatch_status(&operation().id)).expect("durable dispatch state")
    }
    pub fn persisted_table(&self) -> Value {
        read_json(&self.root.join("service").join("table.json"))
    }
    pub fn inspect_service(&self) -> Value {
        rpc(&self.root, &json!({"kind":"inspect"}))["table"].clone()
    }
    pub fn original_result_receipt(&self) -> Value {
        read_json(&self.root.join("original-result-receipt.json"))
    }
    pub fn report(&self, client: &str) -> Value {
        read_json(&self.root.join(format!("report-{client}.json")))
    }
    pub fn dispatch_service(
        &self,
        operation: &RegisteredOperation,
    ) -> Result<ExternalAcceptance, ExternalTransportError> {
        service_acceptance(rpc(
            &self.root,
            &json!({"kind":"dispatch","producer":producer(),"operation":operation,"client":"control","hold_reply":false}),
        ))
    }
    pub fn stop_service(&mut self) {
        if let Some(mut service) = self.service.take() {
            assert_eq!(rpc(&self.root, &json!({"kind":"shutdown"}))["kind"], json!("stopped"));
            service.wait_success();
        }
    }
    pub fn restart_service(&mut self) {
        self.stop_service();
        self.start_service();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.service.take());
        if let Err(error) = fs::remove_dir_all(&self.root) {
            if std::thread::panicking() {
                eprintln!("owned process fixture cleanup: {error}");
            } else {
                panic!("owned process fixture cleanup: {error}");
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
                } else if kind == "lookup" && mode == ServiceMode::UnknownNonIdempotent.name() {
                    json!({"kind":"unknown"})
                } else if kind == "lookup" {
                    match previous {
                        Some(entry) => json!({"kind":"accepted","acceptance":entry["acceptance"]}),
                        None => json!({"kind":"absent"}),
                    }
                } else if mode == ServiceMode::Idempotent.name() && previous.is_some() {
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
                if kind == "dispatch" && request["hold_reply"] == json!(true) {
                    assert_eq!(response["kind"], json!("accepted"));
                    stage(
                        &root,
                        request["client"].as_str().expect("owned client"),
                        Boundary::RemoteAcceptanceBeforeReply.stage(),
                        request["epoch"].as_u64().expect("original confirmed epoch"),
                    );
                    wait_for(
                        || root.join("release-service-reply").exists(),
                        "parent releases withheld service reply after client loss",
                    );
                }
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

async fn seed(store: Arc<DurableJournalStore>) {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
    ))
    .expect("existing checkpoint fixture");
    let checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
        &fixture["plain"]["events"][0]["data"],
    )
    .expect("checkpoint source");
    let mut journal = Journal::open(store, journal_id()).await.expect("native seeded journal");
    assert!(journal.state().open_turn().is_none());
    journal
        .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
            checkpoint,
            placed: Vec::new(),
            model: None,
            turn_id: None,
        })))
        .await
        .expect("durable seeded checkpoint");
    journal
        .append(JournalEvent::ToolIntent(vec![operation().call]))
        .await
        .expect("durable seeded tool intent");
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The re-executed helper process receives its fixture paths from the parent through environment variables."
    )
)]
pub fn client_helper() {
    let root = PathBuf::from(std::env::var_os("TROGONAI_AGENT_DISPATCH_PROCESS_ROOT").expect("owned client root"));
    let configuration = read_json(&PathBuf::from(
        std::env::var_os("TROGONAI_AGENT_DISPATCH_PROCESS_CONFIG").expect("owned client configuration"),
    ));
    let name = configuration["name"].as_str().expect("host worker name");
    let action = configuration["action"].as_str().expect("client action");
    let boundary = Boundary::parse(configuration["boundary"].as_str().expect("fault boundary"));
    block_on(async {
        let store = native_store(&root);
        if matches!(action, "crash" | "fenced") {
            seed(store.clone()).await;
        }
        let claim = store
            .claim(claim_request(name, configuration["predecessor"].as_u64()))
            .await
            .expect("real native worker claim");
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        inbox
            .register(&claim, operation())
            .await
            .expect("register actual seeded intent under current claim");
        let mut changed = operation();
        changed.request_digest = ContentHash::of(b"conflicting host registration");
        assert_eq!(inbox.register(&claim, changed).await, Err(ExternalWorkError::Conflict));
        let transport = IpcTransport::new(&root, name, boundary, claim.epoch().get());
        if boundary == Boundary::IntentBeforeSend {
            pause_client(&root, name, boundary.stage(), claim.epoch().get()).await;
        }
        if matches!(action, "crash" | "fenced") {
            let outcome = inbox.dispatch(&claim, &operation().id, &transport).await;
            if action == "fenced" {
                assert!(
                    matches!(
                        outcome,
                        Err(ExternalWorkError::Authority(
                            HandoffError::Fenced
                                | HandoffError::Storage(trogonai_harness_host::journal::JournalStoreError::Unavailable)
                        ))
                    ),
                    "the raced operation must fail closed: {outcome:?}"
                );
                wait_client_release(&root, name, "stable successor claim").await;
                assert_eq!(
                    store.check(&claim),
                    Err(HandoffError::Fenced),
                    "the original process retains its actual old receipt after completed successor CAS"
                );
                assert!(
                    matches!(
                        inbox.dispatch(&claim, &operation().id, &transport).await,
                        Err(ExternalWorkError::Authority(HandoffError::Fenced))
                    ),
                    "stable stale-claim retry must be fenced before transport"
                );
                write_json(
                    &root.join(format!("report-{name}.json")),
                    &json!({"fenced":true,"pid":std::process::id(),"epoch":claim.epoch().get()}),
                );
                return;
            }
            assert!(matches!(outcome, Ok(DispatchState::Accepted(_))));
            assert_eq!(boundary, Boundary::AcceptedResultBeforeApplication);
            let receipt = inbox
                .accept(
                    &operation().id,
                    DeliveryId::new("terminal-result").expect("stable delivery"),
                    completion("completed original value"),
                )
                .await
                .expect("durable result accepted before process reply/application");
            write_json(
                &root.join("original-result-receipt.json"),
                &serde_json::to_value(&receipt).expect("retained receipt witness"),
            );
            pause_client(&root, name, boundary.stage(), claim.epoch().get()).await;
            panic!("parent must kill the accepted-result client before application");
        }
        let before = inbox
            .dispatch_status(&operation().id)
            .await
            .expect("recreated dispatch evidence");
        if action == "unknown" {
            assert!(matches!(before, DispatchState::Attempted));
            for _ in 0..2 {
                assert!(matches!(
                    inbox.dispatch(&claim, &operation().id, &transport).await,
                    Err(ExternalWorkError::NeedsReconciliation)
                ));
                assert_eq!(
                    inbox
                        .reconcile(&claim, &operation().id, &transport)
                        .await
                        .expect("unknown status retains uncertainty"),
                    DispatchState::Indeterminate
                );
            }
            assert!(matches!(
                inbox.dispatch(&claim, &operation().id, &transport).await,
                Err(ExternalWorkError::NeedsReconciliation)
            ));
            let journal = Journal::open(store, journal_id())
                .await
                .expect("retained ambiguous turn");
            write_json(
                &root.join(format!("report-{name}.json")),
                &json!({"pid":std::process::id(),"epoch":claim.epoch().get(),"state":DispatchState::Indeterminate,"pending":inbox.pending().await.expect("no fabricated result").len(),"ambiguous_calls":journal.state().open_turn().expect("open turn").ambiguous_calls().count()}),
            );
            return;
        }
        assert_eq!(action, "recover");
        let mut state = before.clone();
        if matches!(state, DispatchState::Attempted | DispatchState::Indeterminate) {
            assert!(matches!(
                inbox.dispatch(&claim, &operation().id, &transport).await,
                Err(ExternalWorkError::NeedsReconciliation)
            ));
            state = inbox
                .reconcile(&claim, &operation().id, &transport)
                .await
                .expect("same original operation status");
        }
        if matches!(state, DispatchState::Prepared | DispatchState::ReconciledAbsent) {
            state = inbox
                .dispatch(&claim, &operation().id, &transport)
                .await
                .expect("explicit send only from prepared or proven absence");
        }
        assert!(matches!(state, DispatchState::Accepted(_) | DispatchState::Completed));
        let receipt = inbox
            .accept(
                &operation().id,
                DeliveryId::new("terminal-result").expect("stable original delivery"),
                completion("completed original value"),
            )
            .await
            .expect("recover same terminal delivery after loss");
        assert_eq!(
            inbox
                .accept(
                    &operation().id,
                    DeliveryId::new("terminal-result").expect("exact retry"),
                    completion("completed original value")
                )
                .await
                .expect("exact terminal retry"),
            receipt
        );
        assert_eq!(
            inbox
                .accept(
                    &operation().id,
                    DeliveryId::new("terminal-result").expect("changed retry"),
                    completion("changed result")
                )
                .await,
            Err(ExternalWorkError::Conflict)
        );
        inbox
            .apply_result(&claim, &receipt)
            .await
            .expect("apply only under recreated current owner");
        inbox
            .apply_result(&claim, &receipt)
            .await
            .expect("same application receipt does not repeat a result");
        let mut journal = Journal::open(store, journal_id())
            .await
            .expect("independent final native journal");
        let checkpoint = journal
            .state()
            .open_turn()
            .expect("interrupted turn retained")
            .resume_checkpoint();
        let step = checkpoint.execution.tool_steps.last().expect("recorded result step");
        assert_eq!(step.tool_calls, vec![operation().call]);
        assert_eq!(step.tool_results.len(), 1);
        assert_eq!(step.tool_results[0].output, "completed original value");
        assert!(
            journal.state().inputs().is_empty(),
            "external completion must not become user input"
        );
        journal.snapshot().await.expect("durable applied checkpoint");
        let pending = inbox.pending().await.expect("reopened pending results");
        assert!(pending.is_empty());
        assert_eq!(
            inbox
                .dispatch(&claim, &operation().id, &transport)
                .await
                .expect("terminal dispatch retry"),
            DispatchState::Completed
        );
        write_json(
            &root.join(format!("report-{name}.json")),
            &json!({"pid":std::process::id(),"epoch":claim.epoch().get(),"before":before,"receipt":receipt,"recorded_results":step.tool_results.len(),"pending_after":pending.len()}),
        );
    });
}
