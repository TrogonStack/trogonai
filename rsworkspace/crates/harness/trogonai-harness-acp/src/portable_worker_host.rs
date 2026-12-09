//! Fresh host runtime admission over an existing durable worker-store domain.

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_agent::portable_journal::Journal;
use trogonai_harness_host::handoff::{
    ClaimRequest, HandoffError, HandoffStore, WorkerAdmissionId, WorkerAdmissionMetadata, WorkerAdmissionReceipt,
    WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim, WorkerId,
};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::journal::{
    JournalCursor, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_host::scope_lifecycle::{ScopeDisposition, ScopeGeneration, ScopeStatus};
use trogonai_harness_types::ContentHash;
use trogonai_harness_types::hash::ContentHasher;

use crate::embedding::SessionRuntime;
use crate::worker_handoff::{WorkerError, WorkerSession};
use crate::worker_scheduler::{WorkerActivationSource, WorkerBinding};

/// A bounded host identity from admitted deployment configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostIdentity(WorkerId);

impl HostIdentity {
    /// Validates the identity without granting access to a host.
    pub fn new(value: impl Into<String>) -> Result<Self, HandoffError> {
        WorkerId::new(value).map(Self)
    }
}

/// A host-admitted shared-store domain, independent of a filesystem path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreDomain(WorkerId);

impl StoreDomain {
    /// Validates the name; possession of the name does not admit a store capability.
    pub fn new(value: impl Into<String>) -> Result<Self, HandoffError> {
        WorkerId::new(value).map(Self)
    }
}

/// An exact relocation operation identity retained across host retries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferId(WorkerId);

impl TransferId {
    /// Validates a bounded operation identity.
    pub fn new(value: impl Into<String>) -> Result<Self, HandoffError> {
        WorkerId::new(value).map(Self)
    }
}

/// A host decoder compatibility profile, never a process or capability snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotFormat {
    /// Name admitted by the host's decoder configuration.
    pub name: WorkerId,
    /// Revision of the host's decoder compatibility policy, not a journal wire version.
    pub version: NonZeroU32,
}

impl SnapshotFormat {
    /// The baseline decoder profile, including current and accepted legacy wire formats.
    #[must_use]
    pub fn portable_journal() -> Self {
        #[expect(
            clippy::expect_used,
            reason = "the fixed name is short, nonempty and free of control characters"
        )]
        let name = WorkerId::new("portable-session-journal").expect("fixed format identity");
        Self {
            name,
            version: NonZeroU32::MIN,
        }
    }
}

/// Trusted destination configuration resolved outside transport or model input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProfile {
    /// Destination identity admitted by the deployment owner.
    pub identity: HostIdentity,
    /// Store domain backed by the supplied concrete store capability.
    pub store_domain: StoreDomain,
    /// Decoder format admitted for this scope.
    pub snapshot_format: SnapshotFormat,
    /// Digest of the admitted callback/provider endpoint binding, excluding secrets.
    pub endpoint_binding: ContentHash,
}

/// Host-owned activation admission, restored from configuration on restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostScopeState {
    /// The host permits fresh claims for this registered scope.
    Active,
    /// Only an explicit host action may resume activation.
    Stopped,
    /// The scope may not be reopened by hints or transfer retries.
    Closed,
}

/// Opens fresh host resources without running a model, tool or worker turn.
///
/// Credentials, permissions, network clients and cancellation remain host-owned.
/// The returned runtime must match the admitted canonical session binding.
#[async_trait(?Send)]
pub trait FreshWorkerRuntime<T: HttpTransport + Clone + 'static> {
    /// Reconstructs a runtime from destination-owned capabilities.
    async fn open(&self, binding: &WorkerBinding) -> Result<SessionRuntime<T>, WorkerError>;
}

/// A prepared transfer containing identity and evidence, with no live resources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocationIntent {
    transfer: TransferId,
    binding: WorkerBinding,
    source: WorkerClaim,
    source_profile: HostProfile,
    destination: HostProfile,
    request: ClaimRequest,
    prefix_digest: ContentHash,
    expected: JournalCursor,
}

/// Why fresh host admission or shared-store relocation was refused.
#[derive(Debug, thiserror::Error)]
pub enum HostAdapterError {
    /// The adapter could not durably acknowledge admission.
    #[error("portable worker host is unavailable")]
    Unavailable,
    /// Copying a session into a different store domain is unsupported.
    #[error("cross-store worker relocation is unsupported")]
    CrossStoreUnsupported,
    /// Source and destination cannot decode the same durable journal format.
    #[error("incompatible worker snapshot format")]
    IncompatibleSnapshot,
    /// The destination does not preserve the admitted operation endpoint binding.
    #[error("incompatible worker endpoint binding")]
    IncompatibleEndpoint,
    /// Host/session/journal/request authority does not match the registered scope.
    #[error("portable worker host binding mismatch")]
    BindingMismatch,
    /// The transfer identity was retained with different immutable evidence.
    #[error("worker relocation identity conflicts with retained evidence")]
    TransferConflict,
    /// The deployment owner stopped activation.
    #[error("portable worker host scope is stopped")]
    Stopped,
    /// The deployment owner closed this scope.
    #[error("portable worker host scope is closed")]
    Closed,
    /// The durable authority store refused the request.
    #[error(transparent)]
    Handoff(#[from] HandoffError),
    /// Fresh runtime creation, restore or worker admission failed.
    #[error(transparent)]
    Worker(#[from] WorkerError),
}

/// One exact host-configured invocation, safe to reconstruct after reply loss.
///
/// This adapter can reattach only through the admitted shared store. A profile
/// name or caller-supplied digest is never a substitute for its store capability.
pub struct PortableWorkerHost<T: HttpTransport + Clone + 'static> {
    profile: HostProfile,
    binding: WorkerBinding,
    scope_state: HostScopeState,
    request: ClaimRequest,
    store: Arc<dyn HandoffStore>,
    factory: Rc<dyn FreshWorkerRuntime<T>>,
}

impl<T: HttpTransport + Clone + 'static> PortableWorkerHost<T> {
    /// Retains trusted registration and an exact invocation without opening resources.
    #[must_use]
    pub fn new(
        profile: HostProfile,
        binding: WorkerBinding,
        scope_state: HostScopeState,
        request: ClaimRequest,
        store: Arc<dyn HandoffStore>,
        factory: Rc<dyn FreshWorkerRuntime<T>>,
    ) -> Self {
        Self {
            profile,
            binding,
            scope_state,
            request,
            store,
            factory,
        }
    }

    /// Opens a fresh runtime and restores this exact admitted worker invocation.
    pub async fn reopen(&self) -> Result<WorkerSession<T>, HostAdapterError> {
        let policy = self.admit().await?;
        self.check_reservation().await?;
        let runtime = self.open_runtime().await?;
        self.check_generation(policy.generation).await?;
        self.check_reservation().await?;
        let worker = WorkerSession::claim(runtime, self.store.clone(), self.request.clone()).await?;
        self.check_reservation().await?;
        Ok(worker)
    }

    /// Binds an exact transfer to the acknowledged prefix and current source claim.
    pub async fn prepare_transfer(
        &self,
        source: &WorkerClaim,
        transfer: TransferId,
        destination: HostProfile,
        request: ClaimRequest,
    ) -> Result<RelocationIntent, HostAdapterError> {
        self.admit().await?;
        compatible(&self.profile, &destination)?;
        if source.journal_id() != &self.binding.journal
            || *source != WorkerClaim::confirmed(self.request.clone(), source.epoch())
            || request.journal_id != self.binding.journal
            || request.predecessor != Some(source.epoch())
            || request.worker == *source.worker()
        {
            return Err(HostAdapterError::BindingMismatch);
        }
        self.store.check(source)?;
        let load = self.load_prefix().await?;
        if load.cursor.epoch != source.epoch() {
            return Err(HandoffError::Fenced.into());
        }
        let intent = RelocationIntent {
            transfer,
            binding: self.binding.clone(),
            source: source.clone(),
            source_profile: self.profile.clone(),
            destination,
            request,
            prefix_digest: prefix_digest(&load),
            expected: load.cursor,
        };
        let bytes = intent.bytes()?;
        self.store
            .prepare_worker_admission(intent.admission()?.request().clone())
            .await
            .map_err(admission_error)?;
        self.bind_record(&reservation_key(&intent.binding, &intent.request), &bytes)
            .await?;
        self.bind_record(&transfer_key(&intent.binding, &intent.transfer), &bytes)
            .await?;
        self.store.check(source)?;
        Ok(intent)
    }

    /// Claims shared-store ownership using fresh destination resources before any run.
    pub async fn receive_transfer(&self, intent: &RelocationIntent) -> Result<WorkerSession<T>, HostAdapterError> {
        let policy = self.admit().await?;
        compatible(&intent.source_profile, &self.profile)?;
        if intent.binding != self.binding || intent.destination != self.profile || intent.request != self.request {
            return Err(HostAdapterError::BindingMismatch);
        }
        let bytes = intent.bytes()?;
        let key = transfer_key(&self.binding, &intent.transfer);
        let admitted = self.intent_phase(intent, &bytes).await?;
        if !admitted {
            let load = self.load_prefix().await?;
            if prefix_digest(&load) != intent.prefix_digest {
                return Err(HostAdapterError::TransferConflict);
            }
        }
        let runtime = self.open_runtime().await?;
        self.check_generation(policy.generation).await?;
        self.intent_phase(intent, &bytes).await?;
        let claim = self
            .store
            .admit_worker_admission(&intent.admission()?)
            .await
            .map_err(admission_error)?;
        if claim.predecessor() != Some(intent.source.epoch()) {
            return Err(HostAdapterError::BindingMismatch);
        }
        if !self.intent_phase(intent, &bytes).await? {
            self.store.check(&claim)?;
            let load = self.load_prefix().await?;
            if load.cursor.epoch != claim.epoch() || prefix_digest(&load) != intent.prefix_digest {
                return Err(HostAdapterError::TransferConflict);
            }
            self.store.check(&claim)?;
            self.admit_transfer(&key, &bytes).await?;
        }
        let worker = WorkerSession::claim(runtime, self.store.clone(), self.request.clone()).await?;
        self.check_reservation().await?;
        Ok(worker)
    }

    async fn admit(&self) -> Result<ScopeStatus, HostAdapterError> {
        match self.scope_state {
            HostScopeState::Active => (),
            HostScopeState::Stopped => return Err(HostAdapterError::Stopped),
            HostScopeState::Closed => return Err(HostAdapterError::Closed),
        }
        let status = self.store.scope_status(&self.binding.journal).await?;
        match status.disposition {
            ScopeDisposition::Active => (),
            ScopeDisposition::Stopped => return Err(HostAdapterError::Stopped),
            ScopeDisposition::Closed => return Err(HostAdapterError::Closed),
        }
        if self.request.journal_id != self.binding.journal {
            return Err(HostAdapterError::BindingMismatch);
        }
        if self.profile.snapshot_format != SnapshotFormat::portable_journal() {
            return Err(HostAdapterError::IncompatibleSnapshot);
        }
        Ok(status)
    }

    async fn check_generation(&self, generation: ScopeGeneration) -> Result<(), HostAdapterError> {
        if self.admit().await?.generation != generation {
            return Err(HandoffError::Fenced.into());
        }
        Ok(())
    }

    async fn open_runtime(&self) -> Result<SessionRuntime<T>, HostAdapterError> {
        let runtime = self.factory.open(&self.binding).await?;
        if runtime.id() != &self.binding.session {
            return Err(HostAdapterError::BindingMismatch);
        }
        Ok(runtime)
    }

    async fn load_prefix(&self) -> Result<JournalLoad, HostAdapterError> {
        let load = self
            .store
            .load(&self.binding.journal, LoadBounds::default())
            .await
            .map_err(storage)?;
        Journal::open(
            Arc::new(DecoderPrefix {
                id: self.binding.journal.clone(),
                load: load.clone(),
                blobs: self.store.clone(),
            }),
            self.binding.journal.clone(),
        )
        .await
        .map_err(|_| HostAdapterError::IncompatibleSnapshot)?;
        Ok(load)
    }

    async fn metadata(&self, id: &JournalId) -> Result<JournalLoad, HostAdapterError> {
        let bounds = LoadBounds::new(32 * 1024, 2).map_err(storage)?;
        let load = self.store.load(id, bounds).await.map_err(storage)?;
        if load.snapshot.is_some() || load.cursor.sequence.get() != load.events.len() as u64 {
            return Err(HostAdapterError::TransferConflict);
        }
        Ok(load)
    }

    async fn bind_record(&self, id: &JournalId, bytes: &[u8]) -> Result<(), HostAdapterError> {
        let load = self.metadata(id).await?;
        if load.events.as_slice() == [bytes] {
            return Ok(());
        }
        if !load.events.is_empty() {
            return Err(HostAdapterError::TransferConflict);
        }
        match self.store.append(id, load.cursor, bytes).await {
            Ok(_) => Ok(()),
            Err(JournalStoreError::Fenced | JournalStoreError::ConflictingAppend) => {
                if self.metadata(id).await?.events.as_slice() == [bytes] {
                    Ok(())
                } else {
                    Err(HostAdapterError::TransferConflict)
                }
            }
            Err(error) => Err(storage(error)),
        }
    }

    async fn admit_transfer(&self, id: &JournalId, bytes: &[u8]) -> Result<(), HostAdapterError> {
        let load = self.metadata(id).await?;
        if transfer_phase(&load, bytes)? {
            return Ok(());
        }
        match self.store.append(id, load.cursor, ADMITTED).await {
            Ok(_) => Ok(()),
            Err(JournalStoreError::Fenced | JournalStoreError::ConflictingAppend) => {
                if transfer_phase(&self.metadata(id).await?, bytes)? {
                    Ok(())
                } else {
                    Err(HostAdapterError::TransferConflict)
                }
            }
            Err(error) => Err(storage(error)),
        }
    }

    async fn check_reservation(&self) -> Result<(), HostAdapterError> {
        self.admit().await?;
        let record = self.metadata(&reservation_key(&self.binding, &self.request)).await?;
        if record.events.is_empty() {
            return Ok(());
        }
        let [bytes] = record.events.as_slice() else {
            return Err(HostAdapterError::TransferConflict);
        };
        let value = prepared_metadata(bytes)?;
        if value["binding"] != binding_value(&self.binding)
            || value["request"] != request_value(&self.request)
            || value["destination"] != profile_value(&self.profile)
        {
            return Err(HostAdapterError::BindingMismatch);
        }
        compatible(&metadata_profile(&value["source_profile"])?, &self.profile)?;
        let source = value["source"]
            .as_array()
            .filter(|source| source.len() == 3)
            .ok_or(HostAdapterError::TransferConflict)?;
        let worker = metadata_string(&source[0])?;
        WorkerId::new(worker).map_err(|_| HostAdapterError::TransferConflict)?;
        let epoch = metadata_string(&source[1])?
            .parse::<u64>()
            .ok()
            .filter(|epoch| *epoch != 0)
            .ok_or(HostAdapterError::TransferConflict)?;
        let deadline = metadata_string(&source[2])?
            .parse::<i64>()
            .map_err(|_| HostAdapterError::TransferConflict)?;
        let canonical_source = Value::Array(vec![
            Value::String(worker.to_owned()),
            Value::String(epoch.to_string()),
            Value::String(deadline.to_string()),
        ]);
        if value["source"] != canonical_source {
            return Err(HostAdapterError::TransferConflict);
        }
        if self.request.predecessor.map(|previous| previous.get()) != Some(epoch)
            || self.request.worker.as_str() == worker
        {
            return Err(HostAdapterError::BindingMismatch);
        }
        let transfer = TransferId::new(value["transfer"].as_str().ok_or(HostAdapterError::TransferConflict)?)?;
        transfer_phase(&self.metadata(&transfer_key(&self.binding, &transfer)).await?, bytes)?;
        match self
            .store
            .worker_admission(&self.binding.journal, &WorkerAdmissionId::new(transfer.0.as_str())?)
            .await?
        {
            Some(WorkerAdmissionStatus::Admitted { admission, claim })
                if admission.request().metadata.as_bytes() == bytes
                    && admission.request().destination == self.request
                    && claim == WorkerClaim::confirmed(self.request.clone(), claim.epoch())
                    && claim.epoch().get() == epoch.checked_add(1).ok_or(HostAdapterError::TransferConflict)? => {}
            None => return Ok(()),
            _ => return Err(HostAdapterError::Unavailable),
        }
        Ok(())
    }

    async fn intent_phase(&self, intent: &RelocationIntent, bytes: &[u8]) -> Result<bool, HostAdapterError> {
        self.admit().await?;
        prepared_metadata(bytes)?;
        let reservation = self.metadata(&reservation_key(&self.binding, &self.request)).await?;
        if reservation.events.as_slice() != [bytes] {
            return Err(HostAdapterError::BindingMismatch);
        }
        let receipt = intent.admission()?;
        match self
            .store
            .worker_admission(&self.binding.journal, &receipt.request().id)
            .await?
        {
            Some(WorkerAdmissionStatus::Prepared(previous))
            | Some(WorkerAdmissionStatus::Admitted {
                admission: previous, ..
            }) if previous == receipt => (),
            _ => return Err(HostAdapterError::BindingMismatch),
        }
        transfer_phase(
            &self.metadata(&transfer_key(&self.binding, &intent.transfer)).await?,
            bytes,
        )
    }
}

#[async_trait(?Send)]
impl<T: HttpTransport + Clone + 'static> WorkerActivationSource<T> for PortableWorkerHost<T> {
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<T>, WorkerError> {
        if binding != &self.binding {
            return Err(WorkerError::Admission(HostAdapterError::BindingMismatch.to_string()));
        }
        self.reopen()
            .await
            .map_err(|error| WorkerError::Admission(error.to_string()))
    }
}

mod constants;
use constants::ADMITTED;

fn prepared_metadata(bytes: &[u8]) -> Result<Value, HostAdapterError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| HostAdapterError::TransferConflict)?;
    let fields = [
        "version",
        "transfer",
        "binding",
        "source_profile",
        "source",
        "destination",
        "request",
        "prefix",
    ];
    if value
        .as_object()
        .is_none_or(|object| object.len() != fields.len() || fields.iter().any(|field| !object.contains_key(*field)))
        || value["version"] != 1
        || serde_json::to_vec(&value).map_err(|_| HostAdapterError::TransferConflict)? != bytes
        || ContentHash::parse(metadata_string(&value["prefix"])?).is_none()
    {
        return Err(HostAdapterError::TransferConflict);
    }
    TransferId::new(metadata_string(&value["transfer"])?).map_err(|_| HostAdapterError::TransferConflict)?;
    Ok(value)
}

fn metadata_string(value: &Value) -> Result<&str, HostAdapterError> {
    value.as_str().ok_or(HostAdapterError::TransferConflict)
}

fn metadata_profile(value: &Value) -> Result<HostProfile, HostAdapterError> {
    let fields = value
        .as_array()
        .filter(|fields| fields.len() == 5)
        .ok_or(HostAdapterError::TransferConflict)?;
    let identity = HostIdentity::new(metadata_string(&fields[0])?).map_err(|_| HostAdapterError::TransferConflict)?;
    let store_domain =
        StoreDomain::new(metadata_string(&fields[1])?).map_err(|_| HostAdapterError::TransferConflict)?;
    let name = WorkerId::new(metadata_string(&fields[2])?).map_err(|_| HostAdapterError::TransferConflict)?;
    let version = fields[3]
        .as_u64()
        .and_then(|version| u32::try_from(version).ok())
        .and_then(NonZeroU32::new)
        .ok_or(HostAdapterError::TransferConflict)?;
    let endpoint_binding =
        ContentHash::parse(metadata_string(&fields[4])?).ok_or(HostAdapterError::TransferConflict)?;
    Ok(HostProfile {
        identity,
        store_domain,
        snapshot_format: SnapshotFormat { name, version },
        endpoint_binding,
    })
}

struct DecoderPrefix {
    id: JournalId,
    load: JournalLoad,
    blobs: Arc<dyn HandoffStore>,
}

#[async_trait]
impl JournalStore for DecoderPrefix {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        if id != &self.id {
            return Err(JournalStoreError::Invalid);
        }
        let bytes = self
            .load
            .events
            .iter()
            .try_fold(self.load.snapshot.as_ref().map_or(0, Vec::len), |total, event| {
                total.checked_add(event.len()).ok_or(JournalStoreError::TooLarge)
            })?;
        if bytes > bounds.bytes() || self.load.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        Ok(self.load.clone())
    }

    async fn append(
        &self,
        _id: &JournalId,
        _expected: JournalCursor,
        _event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        Err(JournalStoreError::Fenced)
    }

    async fn checkpoint(
        &self,
        _id: &JournalId,
        _expected: JournalCursor,
        _snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        Err(JournalStoreError::Fenced)
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        if id != &self.id {
            return Err(JournalStoreError::Invalid);
        }
        self.blobs.get_blob(id, digest).await
    }
}

impl RelocationIntent {
    fn admission(&self) -> Result<WorkerAdmissionReceipt, HostAdapterError> {
        Ok(WorkerAdmissionReceipt::confirmed(WorkerAdmissionRequest {
            id: WorkerAdmissionId::new(self.transfer.0.as_str())?,
            source: self.source.clone(),
            expected: self.expected,
            prefix_fingerprint: self.prefix_digest,
            destination: self.request.clone(),
            metadata: WorkerAdmissionMetadata::new(self.bytes()?)?,
        }))
    }

    fn bytes(&self) -> Result<Vec<u8>, HostAdapterError> {
        let mut metadata = serde_json::Map::new();
        metadata.insert("version".to_owned(), Value::from(1));
        metadata.insert(
            "transfer".to_owned(),
            Value::String(self.transfer.0.as_str().to_owned()),
        );
        metadata.insert("binding".to_owned(), binding_value(&self.binding));
        metadata.insert("source_profile".to_owned(), profile_value(&self.source_profile));
        metadata.insert(
            "source".to_owned(),
            Value::Array(vec![
                Value::String(self.source.worker().as_str().to_owned()),
                Value::String(self.source.epoch().get().to_string()),
                Value::String(self.source.deadline().as_millis().to_string()),
            ]),
        );
        metadata.insert("destination".to_owned(), profile_value(&self.destination));
        metadata.insert("request".to_owned(), request_value(&self.request));
        metadata.insert("prefix".to_owned(), Value::String(self.prefix_digest.to_string()));
        serde_json::to_vec(&Value::Object(metadata)).map_err(|_| HostAdapterError::Unavailable)
    }
}

fn binding_value(binding: &WorkerBinding) -> Value {
    Value::Array(vec![
        Value::String(binding.session.as_str().to_owned()),
        Value::String(binding.journal.as_str().to_owned()),
    ])
}

fn request_value(request: &ClaimRequest) -> Value {
    Value::Array(vec![
        Value::String(request.journal_id.as_str().to_owned()),
        Value::String(request.worker.as_str().to_owned()),
        Value::from(request.predecessor.map(|epoch| epoch.get())),
        Value::from(request.deadline.as_millis()),
        Value::from(request.recovery_limit.get()),
    ])
}

fn profile_value(profile: &HostProfile) -> Value {
    Value::Array(vec![
        Value::String(profile.identity.0.as_str().to_owned()),
        Value::String(profile.store_domain.0.as_str().to_owned()),
        Value::String(profile.snapshot_format.name.as_str().to_owned()),
        Value::from(profile.snapshot_format.version.get()),
        Value::String(profile.endpoint_binding.to_string()),
    ])
}

fn transfer_key(binding: &WorkerBinding, transfer: &TransferId) -> JournalId {
    metadata_key("transfer", &binding.journal, transfer.0.as_str())
}

fn reservation_key(binding: &WorkerBinding, request: &ClaimRequest) -> JournalId {
    metadata_key("invocation", &binding.journal, request.worker.as_str())
}

#[expect(
    clippy::expect_used,
    reason = "a short fixed kind and a 64-character hex digest stay within the 128-byte journal id limit"
)]
fn metadata_key(kind: &'static str, journal: &JournalId, identity: &str) -> JournalId {
    // Strings always serialize, and the empty fallback is never hashed in practice.
    let key = serde_json::to_string(&(kind, journal.as_str(), identity)).unwrap_or_default();
    JournalId::new(format!("portable-host-{kind}-{}", ContentHash::of(key.as_bytes())))
        .expect("bounded digest namespace")
}

fn prefix_digest(load: &JournalLoad) -> ContentHash {
    let mut digest = ContentHasher::new();
    digest.update(b"portable-worker-prefix/v1");
    digest.update(&load.cursor.sequence.get().to_le_bytes());
    if let Some(snapshot) = &load.snapshot {
        digest.update(&[1]);
        digest.update(&(snapshot.len() as u64).to_le_bytes());
        digest.update(snapshot);
    } else {
        digest.update(&[0]);
    }
    digest.update(&(load.events.len() as u64).to_le_bytes());
    for event in &load.events {
        digest.update(&(event.len() as u64).to_le_bytes());
        digest.update(event);
    }
    digest.finish()
}

fn transfer_phase(load: &JournalLoad, bytes: &[u8]) -> Result<bool, HostAdapterError> {
    match load.events.as_slice() {
        [prepared] if prepared == bytes => Ok(false),
        [prepared, admitted] if prepared == bytes && admitted == ADMITTED => Ok(true),
        _ => Err(HostAdapterError::TransferConflict),
    }
}

fn compatible(source: &HostProfile, destination: &HostProfile) -> Result<(), HostAdapterError> {
    if source.store_domain != destination.store_domain {
        return Err(HostAdapterError::CrossStoreUnsupported);
    }
    if source.snapshot_format != destination.snapshot_format {
        return Err(HostAdapterError::IncompatibleSnapshot);
    }
    if source.endpoint_binding != destination.endpoint_binding {
        return Err(HostAdapterError::IncompatibleEndpoint);
    }
    Ok(())
}

fn storage(error: JournalStoreError) -> HostAdapterError {
    HostAdapterError::Handoff(HandoffError::Storage(error))
}

fn admission_error(error: HandoffError) -> HostAdapterError {
    match error {
        HandoffError::AdmissionConflict => HostAdapterError::TransferConflict,
        other => HostAdapterError::Handoff(other),
    }
}

#[cfg(test)]
mod tests;
