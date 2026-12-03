#![allow(dead_code, clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Fakes for the five ports of the provider: a scripted guest source, composer, publisher, host
//! and invoker, so every path of a lease runs without a Desktop host.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::Notify;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId, LeaseRequest, LifecycleEvent,
    OciImageRef, ProviderCleanupRequest, ProviderDispatchPayload, ProviderKind,
};
use trogon_sandbox_protocol::{AttemptLedger, LifecycleEmitter};
use trogon_sandbox_wasmcloud_worker::{
    CappedGuest, ComposeError, ComposedComponent, FetchedGuest, GuestComposer, GuestSource, GuestSourceError,
    HostControl, HostControlError, HostIncarnation, ImagePublisher, ImageRetireError, ImageRetireOutcome, ImageRetirer,
    InvokeError, PublishError, PublishTarget, PublishedImage, RunExit, RunInvoker, RunOutcome, WasmcloudConfig,
    WasmcloudLeaseError, WasmcloudPorts, WasmcloudProvider, WorkloadEntry, WorkloadOwnership, WorkloadRenderInput,
    WorkloadState, WorkloadStatus,
};

pub type TestResult = Result<(), Box<dyn std::error::Error>>;

pub const NAMESPACE: &str = "trogon-sandbox-test";

/// The smallest guest admission accepts: it exports `wasi:cli/run@0.3.0`, imports nothing and
/// returns `ok`. The provider tests fake composing and publishing, so they need admissible bytes and
/// no more; the real guests are built from source and composed in `compose_runs_in_wasmtime`.
pub fn guest() -> Vec<u8> {
    wat::parse_str(
        r#"
(component
  (core module $main (func (export "run") (result i32) (i32.const 0)))
  (core instance $main_i (instantiate $main))
  (type $run_t (func async (result (result))))
  (func $run (type $run_t) (canon lift (core func $main_i "run")))
  (instance $run_i (export "run" (func $run)))
  (export "wasi:cli/run@0.3.0" (instance $run_i))
)
"#,
    )
    .expect("the minimal guest is valid")
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A gate a fake waits at until the test opens it, telling the test it was reached.
#[derive(Default)]
pub struct Gate {
    entered: Notify,
    open: Notify,
    armed: Mutex<bool>,
}

impl Gate {
    pub fn armed() -> Arc<Self> {
        let gate = Self::default();
        *lock(&gate.armed) = true;
        Arc::new(gate)
    }

    pub async fn pass(&self) {
        if !*lock(&self.armed) {
            return;
        }
        self.entered.notify_one();
        self.open.notified().await;
    }

    pub async fn reached(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.entered.notified())
            .await
            .expect("the gate was never reached");
    }

    pub fn release(&self) {
        *lock(&self.armed) = false;
        self.open.notify_waiters();
        self.open.notify_one();
    }
}

#[derive(Default)]
pub struct FakeGuests {
    pub gate: Option<Arc<Gate>>,
    pub fetches: AtomicUsize,
}

#[async_trait]
impl GuestSource for FakeGuests {
    async fn fetch(&self, _image: &OciImageRef) -> Result<FetchedGuest, GuestSourceError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.gate {
            gate.pass().await;
        }
        Ok(FetchedGuest {
            bytes: guest(),
            digest: "sha256:guest".to_string(),
        })
    }
}

pub struct FakeComposer;

impl GuestComposer for FakeComposer {
    fn compose(&self, guest: &CappedGuest) -> Result<ComposedComponent, ComposeError> {
        Ok(ComposedComponent::from_validated(guest.bytes().to_vec()))
    }
}

#[derive(Default)]
pub struct FakePublisher {
    pub published: Mutex<Vec<String>>,
    pub gate: Option<Arc<Gate>>,
}

#[async_trait]
impl ImagePublisher for FakePublisher {
    async fn publish(&self, repository: &str, component: &ComposedComponent) -> Result<PublishedImage, PublishError> {
        lock(&self.published).push(repository.to_string());
        if let Some(gate) = &self.gate {
            gate.pass().await;
        }
        let digest = format!("sha256:{}", component.sha256_hex());
        Ok(PublishedImage::new(format!("{repository}:latest@{digest}"), digest))
    }
}

/// Records the repositories retired, and what each retire reports.
#[derive(Default)]
pub struct FakeImages {
    pub retired: Mutex<Vec<String>>,
    pub unsupported: Mutex<bool>,
}

#[async_trait]
impl ImageRetirer for FakeImages {
    async fn retire(&self, repository: &str) -> Result<ImageRetireOutcome, ImageRetireError> {
        lock(&self.retired).push(repository.to_string());
        if *lock(&self.unsupported) {
            return Ok(ImageRetireOutcome::DeleteUnsupported { tags: 1 });
        }
        Ok(ImageRetireOutcome::Deleted(1))
    }
}

/// An in-memory host. Every workload it holds shows `state` once applied.
pub struct FakeHost {
    pub workloads: Arc<Mutex<BTreeMap<(String, String), WorkloadEntry>>>,
    pub state: Mutex<WorkloadState>,
    pub lose_apply_reply: Mutex<bool>,
    pub fail_deletes: Mutex<bool>,
    /// A host with no way to list, as a washlet.
    pub list_unsupported: Mutex<bool>,
    pub apply_gate: Option<Arc<Gate>>,
    pub late_apply_gate: Option<Arc<Gate>>,
    pub heartbeat_start: Mutex<Option<String>>,
    pub get_gate: Option<Arc<Gate>>,
    pub applies: AtomicUsize,
    /// The memory budget and worker id of each apply.
    pub inputs: Mutex<Vec<(u32, String)>>,
    pub deletes: AtomicUsize,
}

impl Default for FakeHost {
    fn default() -> Self {
        Self {
            workloads: Arc::default(),
            state: Mutex::new(WorkloadState::Running),
            lose_apply_reply: Mutex::new(false),
            fail_deletes: Mutex::new(false),
            list_unsupported: Mutex::new(false),
            apply_gate: None,
            late_apply_gate: None,
            heartbeat_start: Mutex::new(None),
            get_gate: None,
            applies: AtomicUsize::new(0),
            inputs: Mutex::default(),
            deletes: AtomicUsize::new(0),
        }
    }
}

impl FakeHost {
    pub fn names(&self) -> Vec<String> {
        lock(&self.workloads).keys().map(|(_, name)| name.clone()).collect()
    }

    pub fn seed(&self, namespace: &str, name: &str, annotations: &[(&str, &str)]) {
        let entry = WorkloadEntry {
            namespace: namespace.to_string(),
            name: name.to_string(),
            annotations: annotations
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            status: status(WorkloadState::Running),
            ownership: WorkloadOwnership::Annotations,
        };
        lock(&self.workloads).insert((namespace.to_string(), name.to_string()), entry);
    }

    pub fn only_workload(&self) -> Option<WorkloadEntry> {
        lock(&self.workloads).values().next().cloned()
    }
}

fn status(state: WorkloadState) -> WorkloadStatus {
    WorkloadStatus {
        state,
        image_digests: BTreeMap::new(),
        last_transition: None,
        observed_revision: None,
        restarts: 0,
        invocations_total: 0,
        signature: None,
    }
}

#[async_trait]
impl HostControl for FakeHost {
    fn incarnation(&self, _namespace: &str, _name: &str) -> Option<HostIncarnation> {
        lock(&self.heartbeat_start).clone().map(|started_at| HostIncarnation {
            host: "wash".to_owned(),
            started_at: Some(started_at),
        })
    }

    fn has_restarted(&self, incarnation: &HostIncarnation) -> bool {
        *lock(&self.heartbeat_start) != incarnation.started_at
    }

    async fn apply(&self, input: &WorkloadRenderInput<'_>) -> Result<(), HostControlError> {
        self.applies.fetch_add(1, Ordering::SeqCst);
        lock(&self.inputs).push((input.memory_mib.get(), input.worker_id.to_string()));
        let entry = WorkloadEntry {
            namespace: input.namespace.to_string(),
            name: input.name().to_string(),
            annotations: input.ownership_annotations(),
            status: status(lock(&self.state).clone()),
            ownership: WorkloadOwnership::Annotations,
        };
        if let Some(gate) = &self.late_apply_gate {
            let gate = gate.clone();
            let workloads = self.workloads.clone();
            tokio::spawn(async move {
                gate.pass().await;
                lock(&workloads).insert((entry.namespace.clone(), entry.name.clone()), entry);
            });
            return std::future::pending().await;
        }
        lock(&self.workloads).insert((entry.namespace.clone(), entry.name.clone()), entry);
        // The host has taken the workload; only the reply is held back.
        if let Some(gate) = &self.apply_gate {
            gate.pass().await;
        }
        if *lock(&self.lose_apply_reply) {
            return Err(HostControlError::Timeout);
        }
        Ok(())
    }

    async fn get(&self, namespace: &str, name: &str) -> Result<Option<WorkloadEntry>, HostControlError> {
        if let Some(gate) = &self.get_gate {
            gate.pass().await;
        }
        Ok(lock(&self.workloads)
            .get(&(namespace.to_string(), name.to_string()))
            .cloned())
    }

    async fn delete(&self, namespace: &str, name: &str) -> Result<(), HostControlError> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        if *lock(&self.fail_deletes) {
            return Err(HostControlError::Timeout);
        }
        lock(&self.workloads).remove(&(namespace.to_string(), name.to_string()));
        Ok(())
    }

    async fn list(&self, namespace: &str) -> Result<Vec<WorkloadEntry>, HostControlError> {
        if *lock(&self.list_unsupported) {
            return Err(HostControlError::ListUnsupported);
        }
        Ok(lock(&self.workloads)
            .values()
            .filter(|entry| entry.namespace == namespace)
            .cloned()
            .collect())
    }
}

/// What the invoker does when the guest is invoked.
#[derive(Clone, Copy)]
pub enum Script {
    Ok {
        stdout: &'static str,
        stderr: &'static str,
    },
    GuestErr,
    Trap,
    TimedOut,
    Ambiguous,
    /// Never returns, as a guest that runs until its connection is dropped.
    Hang,
}

pub struct FakeInvoker {
    pub script: Mutex<Script>,
    pub invocations: AtomicUsize,
    pub tokens: Mutex<Vec<String>>,
    pub deadlines: Mutex<Vec<Duration>>,
    pub gate: Option<Arc<Gate>>,
}

impl FakeInvoker {
    pub fn new(script: Script) -> Self {
        Self {
            script: Mutex::new(script),
            invocations: AtomicUsize::new(0),
            tokens: Mutex::default(),
            deadlines: Mutex::default(),
            gate: None,
        }
    }
}

async fn connection_error() -> reqwest::Error {
    reqwest::Client::new()
        .get("http://127.0.0.1:1")
        .send()
        .await
        .expect_err("nothing listens on port 1")
}

#[async_trait]
impl RunInvoker for FakeInvoker {
    async fn run(
        &self,
        _ingress_url: &str,
        _host: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<RunOutcome, InvokeError> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        lock(&self.tokens).push(token.to_string());
        lock(&self.deadlines).push(deadline);
        if let Some(gate) = &self.gate {
            gate.pass().await;
        }
        let outcome = |exit, stdout: &str, stderr: &str| RunOutcome {
            exit,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let script = *lock(&self.script);
        match script {
            Script::Ok { stdout, stderr } => Ok(outcome(RunExit::Ok, stdout, stderr)),
            Script::GuestErr => Ok(outcome(RunExit::Err, "", "boom\n")),
            Script::Trap => Err(InvokeError::GuestTrap),
            Script::TimedOut => Err(InvokeError::TimedOut),
            Script::Ambiguous => Err(InvokeError::Ambiguous(connection_error().await)),
            Script::Hang => std::future::pending().await,
        }
    }
}

#[derive(Default)]
pub struct Recorder {
    output_gate: Option<Arc<Gate>>,
    pub events: Mutex<Vec<LifecycleEvent>>,
}

impl Recorder {
    pub fn events(&self) -> Vec<LifecycleEvent> {
        lock(&self.events).clone()
    }

    pub fn has(&self, wanted: impl Fn(&LifecycleEvent) -> bool) -> bool {
        self.events().iter().any(wanted)
    }

    pub fn cancelled(&self) -> bool {
        self.has(|e| matches!(e, LifecycleEvent::Cancelled { .. }))
    }

    pub fn completed(&self) -> bool {
        self.has(|e| matches!(e, LifecycleEvent::Completed { .. }))
    }

    pub fn failed(&self) -> bool {
        self.has(|e| matches!(e, LifecycleEvent::Failed { .. }))
    }
}

#[async_trait]
impl LifecycleEmitter for Recorder {
    async fn emit(&self, event: LifecycleEvent) {
        if matches!(event, LifecycleEvent::Output { .. })
            && let Some(gate) = &self.output_gate
        {
            gate.pass().await;
        }
        lock(&self.events).push(event);
    }
}

/// Everything a test drives and inspects.
pub struct Rig {
    pub provider: Arc<WasmcloudProvider>,
    pub host: Arc<FakeHost>,
    pub invoker: Arc<FakeInvoker>,
    pub publisher: Arc<FakePublisher>,
    pub images: Arc<FakeImages>,
    pub guests: Arc<FakeGuests>,
    pub events: Arc<Recorder>,
    pub worker_id: String,
    pub ledger_path: std::path::PathBuf,
}

pub struct RigBuilder {
    pub invoker: FakeInvoker,
    pub publisher: FakePublisher,
    pub guests: FakeGuests,
    pub apply_gate: Option<Arc<Gate>>,
    pub max_leases: u32,
    pub composer: Arc<dyn GuestComposer>,
    pub output_gate: Option<Arc<Gate>>,
}

impl RigBuilder {
    pub fn new(script: Script) -> Self {
        Self {
            invoker: FakeInvoker::new(script),
            publisher: FakePublisher::default(),
            guests: FakeGuests::default(),
            apply_gate: None,
            max_leases: 4,
            composer: Arc::new(FakeComposer),
            output_gate: None,
        }
    }

    pub fn build(self, dir: &std::path::Path) -> Result<Rig, Box<dyn std::error::Error>> {
        let host = Arc::new(FakeHost {
            apply_gate: self.apply_gate.clone(),
            ..FakeHost::default()
        });
        self.build_on(host, dir)
    }

    /// Builds the rig over a host that outlives it, as a restarted worker sees the same host.
    pub fn build_on(self, host: Arc<FakeHost>, dir: &std::path::Path) -> Result<Rig, Box<dyn std::error::Error>> {
        let invoker = Arc::new(self.invoker);
        let publisher = Arc::new(self.publisher);
        let guests = Arc::new(self.guests);
        let events = Arc::new(Recorder {
            output_gate: self.output_gate,
            ..Default::default()
        });
        let ledger_path = dir.join("ledger.db");
        let ledger = Arc::new(AttemptLedger::open(&ledger_path, ProviderKind::Wasmcloud, None)?);
        let images = Arc::new(FakeImages::default());
        let worker_id = ledger.worker_id().as_str().to_string();
        let ports = WasmcloudPorts {
            images: images.clone(),
            guests: guests.clone(),
            composer: self.composer,
            publisher: publisher.clone(),
            host: host.clone(),
            invoker: invoker.clone(),
        };
        let mut config = WasmcloudConfig::new(
            NAMESPACE,
            "oci.localhost:8200/trogon-sandbox".parse::<PublishTarget>()?,
            "http://127.0.0.1:8200",
            "localhost",
            true,
            self.max_leases,
        );
        config.poll_interval = Duration::from_millis(5);
        config.start_timeout = Duration::from_secs(2);
        config.reclaim_timeout = Duration::from_secs(2);
        config.apply_settle_window = Duration::from_millis(100);
        config.attempt_files = Some(dir.join("attempt-files"));
        let provider = Arc::new(WasmcloudProvider::with_emitter(ports, config, ledger, events.clone()));
        Ok(Rig {
            provider,
            host,
            invoker,
            publisher,
            images,
            guests,
            events,
            worker_id,
            ledger_path,
        })
    }
}

impl Rig {
    /// The repositories the provider asked the registry to delete.
    pub fn retired(&self) -> Vec<String> {
        lock(&self.images.retired).clone()
    }

    /// Seeds a workload this rig's worker placed for `lease` and `attempt`.
    pub fn seed_owned(&self, name: &str, lease: &str, attempt: &str) {
        self.host.seed(
            NAMESPACE,
            name,
            &[
                ("trogon.sandbox/worker", &self.worker_id),
                ("trogon.sandbox/lease", lease),
                ("trogon.sandbox/attempt", attempt),
            ],
        );
    }
}

pub fn request() -> Result<LeaseRequest, serde_json::Error> {
    serde_json::from_value(json!({
        "tenant": "acme",
        "provider_pref": ["wasmcloud"],
        "spec": {
            "image": { "kind": "registry", "reference": { "registry": "registry.example", "repository": "acme/hello" } },
            "workspace": { "empty": {} },
            "cpu_seconds": 7,
            "memory_mib": 64,
            "env": { "GREETING": "hi" },
            "boot_mode": "entrypoint_default",
        },
        "ttl_seconds": 60,
        "idempotency_key": "key-1",
    }))
}

// Shared by the lease tests that drive the provider directly.

pub fn ok() -> Script {
    Script::Ok {
        stdout: "hello\nworld",
        stderr: "warn\n",
    }
}

/// The error a failed lease carried, so tests match variants instead of messages.
/// Any other failure comes back unchanged as the original provider error.
pub fn lease_error(
    error: trogon_sandbox_protocol::ProviderError,
) -> Result<Box<WasmcloudLeaseError>, trogon_sandbox_protocol::ProviderError> {
    use trogon_sandbox_protocol::ProviderError;
    use trogon_sandbox_wasmcloud_worker::WasmcloudDispatchError;
    match error {
        ProviderError::Backend(source) => match source.downcast::<WasmcloudDispatchError>() {
            Ok(dispatch) => match *dispatch {
                WasmcloudDispatchError::Lease(lease) => Ok(Box::new(lease)),
                other => Err(ProviderError::Backend(Box::new(other))),
            },
            Err(source) => Err(ProviderError::Backend(source)),
        },
        other => Err(other),
    }
}

pub fn payload(rig: &Rig, lease: &str, attempt: &str) -> Result<ProviderDispatchPayload, Box<dyn std::error::Error>> {
    Ok(ProviderDispatchPayload {
        lease_id: LeaseId::new(lease),
        request: request()?,
        correlation_id: None,
        resolved_drives: Vec::new(),
        target: Some(DispatchTarget {
            worker_id: rig.provider.dispatch_ledger().worker_id().clone(),
            attempt_id: DispatchAttemptId::new(attempt.to_string())?,
            epoch: None,
        }),
    })
}

pub async fn settled(rig: &Rig) {
    for _ in 0..200 {
        if rig.provider.occupied().await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the provider never settled");
}

pub fn cleanup_for(payload: &ProviderDispatchPayload) -> ProviderCleanupRequest {
    ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: payload.lease_id.clone(),
            provider: ProviderKind::Wasmcloud,
            target: payload.target.clone().expect("target"),
        },
        intent: CancelIntent::Release,
    }
}
