//! Bounded private retention of actual child output, separate from fresh approval.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use trogonai_harness_host::private_state::{
    DurableError, HostFailureError, LeafName, LockError, PrivateFileLock, PrivateStore,
};
use trogonai_harness_host::{CancelToken, Clock, ExitStatus, Timer};
use trogonai_harness_types::ContentHash;

use super::{ChildOutput, ChildOutputError, GitRevision, NativeChildOutputs, OutputEvidence};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
/// Host-selected stable output identity that cannot name a path.
pub struct ChildOutputId(LeafName);

#[derive(Debug, Clone, PartialEq, Eq)]
/// Host recipe identity used for correlation, never a claim that validation ran.
pub struct HostValidationPolicyId(LeafName);

fn identity(value: String) -> Result<LeafName, OutputRegistryError> {
    if value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(OutputRegistryError::InvalidEvidence);
    }
    LeafName::new(value).map_err(|_| OutputRegistryError::InvalidEvidence)
}

impl ChildOutputId {
    /// Rejects empty, oversized and path-shaped identities before storage is reachable.
    pub fn new(value: impl Into<String>) -> Result<Self, OutputRegistryError> {
        identity(value.into()).map(Self)
    }

    /// The validated host identity, without a filesystem path.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl HostValidationPolicyId {
    /// Admits only a bounded host recipe identifier, without command contents.
    pub fn new(value: impl Into<String>) -> Result<Self, OutputRegistryError> {
        identity(value.into()).map(Self)
    }

    /// The recipe identity used to correlate actual validation evidence.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Debug, Clone, Copy)]
/// Finite admission budgets for complete retained evidence and lock acquisition.
pub struct OutputRegistryLimits {
    record_bytes: NonZeroUsize,
    records: NonZeroUsize,
    total_bytes: NonZeroUsize,
    lock_timeout: Duration,
}

impl OutputRegistryLimits {
    /// Requires positive finite budgets and a bounded lock wait.
    pub fn new(
        record_bytes: usize,
        records: usize,
        total_bytes: usize,
        lock_timeout: Duration,
    ) -> Result<Self, OutputRegistryError> {
        if record_bytes > total_bytes
            || total_bytes > 64 * 1024 * 1024
            || records > 1024
            || lock_timeout.is_zero()
            || lock_timeout > Duration::from_secs(60)
        {
            return Err(OutputRegistryError::Bounds);
        }
        Ok(Self {
            record_bytes: NonZeroUsize::new(record_bytes).ok_or(OutputRegistryError::Bounds)?,
            records: NonZeroUsize::new(records).ok_or(OutputRegistryError::Bounds)?,
            total_bytes: NonZeroUsize::new(total_bytes).ok_or(OutputRegistryError::Bounds)?,
            lock_timeout,
        })
    }

    /// Maximum encoded bytes for one complete evidence record.
    pub fn record_bytes(self) -> usize {
        self.record_bytes.get()
    }
    /// Maximum retained identities in this admitted registry.
    pub fn records(self) -> usize {
        self.records.get()
    }
    /// Maximum complete retained registry bytes.
    pub fn total_bytes(self) -> usize {
        self.total_bytes.get()
    }
    /// Maximum wait for the registry publication lock.
    pub fn lock_timeout(self) -> Duration {
        self.lock_timeout
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Stable evidence identity; possessing it grants no integration authority.
pub struct OutputReceipt {
    /// Stable host-selected output identity.
    pub id: ChildOutputId,
    /// Digest of the complete actual captured patch bytes.
    pub patch_digest: ContentHash,
    /// Digest binding the complete retained evidence record.
    pub evidence_digest: ContentHash,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Expected file content and executable state after applying the reviewed patch.
pub struct RetainedFileImage {
    /// Digest of the complete expected file contents.
    pub digest: ContentHash,
    /// Expected executable permission bit.
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Actual capture evidence with secret-bearing command arguments and environment excluded.
pub struct RetainedValidationEvidence {
    /// Host recipe identity, with no implied validation authority.
    pub policy: HostValidationPolicyId,
    /// Actual admitted validation executable, without its arguments.
    pub program: PathBuf,
    /// Actual child working directory used for validation.
    pub cwd: PathBuf,
    /// Effective timeout applied to actual validation.
    pub timeout: Duration,
    /// Digest of the complete actual captured patch bytes.
    pub patch_digest: ContentHash,
    /// Actual process exit status, including failed validation.
    pub status: ExitStatus,
    /// Complete bounded actual stdout; it is evidence, not parsed authority.
    pub stdout: Vec<u8>,
    /// Complete bounded actual stderr.
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
/// Immutable review evidence, deliberately separate from live commands and approval.
pub struct RetainedChildOutput {
    receipt: OutputReceipt,
    base: GitRevision,
    source_revision: GitRevision,
    workspace: PathBuf,
    parent: PathBuf,
    patch: Vec<u8>,
    postimages: BTreeMap<PathBuf, Option<RetainedFileImage>>,
    validation: RetainedValidationEvidence,
    parent_identity: super::Workspace,
    seal: Arc<()>,
}

impl RetainedChildOutput {
    /// Exact retained evidence identity, without execution authority.
    pub fn receipt(&self) -> &OutputReceipt {
        &self.receipt
    }
    /// Original parent revision the complete patch was reviewed against.
    pub fn base(&self) -> &GitRevision {
        &self.base
    }
    /// Child HEAD captured independently of its uncommitted edits.
    pub fn source_revision(&self) -> &GitRevision {
        &self.source_revision
    }
    /// Canonical child workspace captured with the evidence.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }
    /// Canonical parent root identified by the captured output.
    pub fn parent(&self) -> &Path {
        &self.parent
    }
    /// Complete patch bytes; a display truncation is never substituted.
    pub fn patch(&self) -> &[u8] {
        &self.patch
    }
    /// Affected relative paths and expected file state, with None denoting deletion.
    pub fn postimages(&self) -> &BTreeMap<PathBuf, Option<RetainedFileImage>> {
        &self.postimages
    }
    /// Actual validation evidence with command arguments and environment excluded.
    pub fn validation(&self) -> &RetainedValidationEvidence {
        &self.validation
    }
}

#[derive(Debug, Clone)]
/// Registry-issued continuation that cannot be fabricated from an output name.
pub struct OutputListCursor {
    registry: Arc<()>,
    snapshot: ContentHash,
    after: ChildOutputId,
}

#[derive(Debug)]
/// Bounded review inventory with an explicit continuation.
pub struct OutputPage {
    /// Verified evidence summaries within this requested page.
    pub outputs: Vec<OutputReceipt>,
    /// Continuation required when further retained evidence exists.
    pub next: Option<OutputListCursor>,
}

#[derive(Debug)]
/// Fresh process-local host approval that is never part of retained evidence.
pub struct RetainedIntegrationAuthority {
    authority: super::IntegrationAuthority,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
/// Typed refusals that never authorize replay, rollback or parent mutation.
pub enum OutputRegistryError {
    #[error("durable child output is unsupported")]
    /// The durable implementation or integration capability is absent.
    Unsupported,
    #[error("unknown retained child output")]
    /// No evidence exists for this admitted identity.
    Unknown,
    #[error("conflicting retained child output")]
    /// An identity or continuation disagrees with retained evidence.
    Conflict,
    #[error("child output registry bounds exceeded")]
    /// Complete evidence exceeds an admitted finite budget.
    Bounds,
    #[error("invalid retained child output evidence")]
    /// Schema, hashes or evidence invariants cannot be established.
    InvalidEvidence,
    #[error("unsafe child output storage path")]
    /// Private storage or evidence paths fail the admitted boundary.
    UnsafePath,
    #[error("child output storage unavailable")]
    /// The host could not access evidence storage.
    Storage,
    #[error("child output storage acknowledgement indeterminate")]
    /// A write may have persisted without a confirmed acknowledgement.
    Indeterminate,
    #[error("fresh explicit retained-output integration authority required")]
    /// Reopening evidence did not authorize parent integration.
    AuthorityRequired,
}

/// Host-admitted private evidence registry; no stored record grants integration authority.
pub struct ChildOutputRegistry {
    store: PrivateStore,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
    limits: OutputRegistryLimits,
    seal: Arc<()>,
}

impl ChildOutputRegistry {
    /// Installs an admitted private store and finite policy, creating no evidence or authority.
    pub fn new(
        store: PrivateStore,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
        limits: OutputRegistryLimits,
    ) -> Self {
        Self {
            store,
            clock,
            timer,
            cancel,
            limits,
            seal: Arc::new(()),
        }
    }

    /// Atomically retains complete actual capture evidence, or reconciles its exact retry.
    pub async fn retain(
        &self,
        id: ChildOutputId,
        output: &ChildOutput,
        validation_policy: HostValidationPolicyId,
    ) -> Result<OutputReceipt, OutputRegistryError> {
        let record = StoredOutput::capture(id, output, validation_policy, self.limits)?;
        record.validate(self.limits)?;
        let (_guard, mut catalog) = self.read().await?;
        if let Some(existing) = catalog
            .records
            .iter()
            .find(|entry| entry.evidence.id == record.evidence.id)
        {
            if existing != &record {
                return Err(OutputRegistryError::Conflict);
            }
            self.store.sync().await.map_err(durable_error)?;
            return record.receipt();
        }
        if catalog.records.len() >= self.limits.records() {
            return Err(OutputRegistryError::Bounds);
        }
        let receipt = record.receipt()?;
        catalog.records.push(record);
        catalog.records.sort_by(|a, b| a.evidence.id.cmp(&b.evidence.id));
        catalog.digest = catalog.expected_digest(self.limits)?;
        let bytes = catalog.encode(self.limits)?;
        self.store
            .replace(&catalog_name(), &bytes)
            .await
            .map_err(durable_error)?;
        Ok(receipt)
    }

    /// Reopens verified review evidence with a new instance identity and no approval.
    pub async fn reopen(&self, id: &ChildOutputId) -> Result<RetainedChildOutput, OutputRegistryError> {
        let (_guard, catalog) = self.read().await?;
        let record = catalog
            .records
            .into_iter()
            .find(|record| record.evidence.id == id.as_str())
            .ok_or(OutputRegistryError::Unknown)?;
        self.store.sync().await.map_err(durable_error)?;
        record.reopen()
    }

    /// Lists verified evidence from one immutable catalog snapshot in bounded pages.
    pub async fn list(
        &self,
        limit: NonZeroUsize,
        after: Option<&OutputListCursor>,
    ) -> Result<OutputPage, OutputRegistryError> {
        let (_guard, catalog) = self.read().await?;
        let snapshot = ContentHash::of(&catalog.encode(self.limits)?);
        let start = match after {
            None => 0,
            Some(cursor) => {
                if !Arc::ptr_eq(&cursor.registry, &self.seal) || cursor.snapshot != snapshot {
                    return Err(OutputRegistryError::Conflict);
                }
                catalog
                    .records
                    .iter()
                    .position(|record| record.evidence.id == cursor.after.as_str())
                    .ok_or(OutputRegistryError::Conflict)?
                    + 1
            }
        };
        let end = start.saturating_add(limit.get()).min(catalog.records.len());
        let outputs = catalog.records[start..end]
            .iter()
            .map(StoredOutput::receipt)
            .collect::<Result<Vec<_>, _>>()?;
        let next = if end < catalog.records.len() {
            Some(OutputListCursor {
                registry: self.seal.clone(),
                snapshot,
                after: outputs.last().ok_or(OutputRegistryError::InvalidEvidence)?.id.clone(),
            })
        } else {
            None
        };
        self.store.sync().await.map_err(durable_error)?;
        Ok(OutputPage { outputs, next })
    }

    /// Admits only a freshly reviewed reopened instance and its current parent preimage.
    pub async fn admit_integration(
        &self,
        native: &NativeChildOutputs,
        parent: &Path,
        output: &RetainedChildOutput,
        reviewed_evidence_digest: ContentHash,
    ) -> Result<RetainedIntegrationAuthority, OutputRegistryError> {
        if output.receipt.evidence_digest != reviewed_evidence_digest {
            return Err(OutputRegistryError::AuthorityRequired);
        }
        self.check_retained(output).await?;
        let authority = output
            .with_evidence(|evidence| native.admit_evidence(parent, evidence, output.receipt.patch_digest))
            .map_err(integration_error)?;
        Ok(RetainedIntegrationAuthority { authority })
    }

    /// Applies exact retained evidence through current native parent and postimage guards.
    pub async fn apply(
        &self,
        native: &NativeChildOutputs,
        parent: &Path,
        output: &RetainedChildOutput,
        authority: Option<&RetainedIntegrationAuthority>,
    ) -> Result<super::IntegrationReceipt, OutputRegistryError> {
        let authority = authority.ok_or(OutputRegistryError::AuthorityRequired)?;
        if !Arc::ptr_eq(&authority.authority.seal, &output.seal) {
            return Err(OutputRegistryError::AuthorityRequired);
        }
        self.check_retained(output).await?;
        output
            .with_evidence(|evidence| native.apply_evidence(parent, evidence, Some(&authority.authority)))
            .map_err(integration_error)
    }

    async fn check_retained(&self, output: &RetainedChildOutput) -> Result<(), OutputRegistryError> {
        let current = self.reopen(&output.receipt.id).await?;
        if current.receipt != output.receipt {
            return Err(OutputRegistryError::Conflict);
        }
        Ok(())
    }

    async fn read(&self) -> Result<(PrivateFileLock, Catalog), OutputRegistryError> {
        if self.cancel.is_cancelled() {
            return Err(OutputRegistryError::Storage);
        }
        let root = self.store.handle().stat().await.map_err(host_error)?;
        if !root.is_private_dir() || root.owner.is_none() {
            return Err(OutputRegistryError::UnsafePath);
        }
        let lock_name = LeafName::new("child-output.lock").map_err(|_| OutputRegistryError::Storage)?;
        let guard = self
            .store
            .lock(
                &lock_name,
                self.limits.lock_timeout(),
                self.clock.as_ref(),
                self.timer.as_ref(),
                &self.cancel,
            )
            .await
            .map_err(|error| match error {
                LockError::Unavailable(error) => durable_error(error),
                _ => OutputRegistryError::Storage,
            })?;
        let lock = self
            .store
            .handle()
            .stat_child(&lock_name)
            .await
            .map_err(host_error)?
            .ok_or(OutputRegistryError::Storage)?;
        if !lock.is_private_file() || lock.owner != root.owner {
            return Err(OutputRegistryError::UnsafePath);
        }
        let catalog = match self
            .store
            .handle()
            .open_child_file(&catalog_name())
            .await
            .map_err(host_error)?
        {
            None => Catalog::empty(self.limits)?,
            Some(file) => {
                let before = file.stat().await.map_err(host_error)?;
                if !before.is_private_file() || before.owner != root.owner {
                    return Err(OutputRegistryError::UnsafePath);
                }
                let bytes = file.read_all(self.limits.total_bytes()).await.map_err(host_error)?;
                let after = file.stat().await.map_err(host_error)?;
                if before != after {
                    return Err(OutputRegistryError::InvalidEvidence);
                }
                let text = std::str::from_utf8(&bytes).map_err(|_| OutputRegistryError::InvalidEvidence)?;
                if !trogonai_harness_types::json::is_strict_document(text) {
                    return Err(OutputRegistryError::InvalidEvidence);
                }
                let catalog: Catalog =
                    serde_json::from_slice(&bytes).map_err(|_| OutputRegistryError::InvalidEvidence)?;
                catalog.validate(self.limits)?;
                catalog
            }
        };
        Ok((guard, catalog))
    }
}

#[expect(clippy::expect_used, reason = "a fixed ASCII file name is always a valid leaf")]
fn catalog_name() -> LeafName {
    LeafName::new("child-outputs.json").expect("fixed leaf")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    records: Vec<StoredOutput>,
    digest: ContentHash,
}

impl Catalog {
    fn empty(limits: OutputRegistryLimits) -> Result<Self, OutputRegistryError> {
        let records = Vec::<StoredOutput>::new();
        let version = 2;
        let digest = ContentHash::of(&encode_bounded(&(version, &records), limits.total_bytes())?);
        Ok(Self {
            version,
            records,
            digest,
        })
    }

    fn expected_digest(&self, limits: OutputRegistryLimits) -> Result<ContentHash, OutputRegistryError> {
        Ok(ContentHash::of(&encode_bounded(
            &(self.version, &self.records),
            limits.total_bytes(),
        )?))
    }

    fn validate(&self, limits: OutputRegistryLimits) -> Result<(), OutputRegistryError> {
        // Unbound older catalogs cannot prove a complete inventory.
        if self.version != 2 {
            return Err(OutputRegistryError::InvalidEvidence);
        }
        if self.records.len() > limits.records() {
            return Err(OutputRegistryError::Bounds);
        }
        let mut previous: Option<&str> = None;
        for record in &self.records {
            record.validate(limits)?;
            if previous.is_some_and(|id| id >= record.evidence.id.as_str()) {
                return Err(OutputRegistryError::InvalidEvidence);
            }
            previous = Some(&record.evidence.id);
        }
        if self.digest != self.expected_digest(limits)? {
            return Err(OutputRegistryError::InvalidEvidence);
        }
        Ok(())
    }

    fn encode(&self, limits: OutputRegistryLimits) -> Result<Vec<u8>, OutputRegistryError> {
        self.validate(limits)?;
        encode_bounded(self, limits.total_bytes())
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredOutput {
    evidence: Evidence,
    evidence_digest: ContentHash,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    id: String,
    base: String,
    source_revision: String,
    workspace: PathBuf,
    parent: ParentEvidence,
    patch: Vec<u8>,
    postimages: BTreeMap<PathBuf, Option<FileEvidence>>,
    validation: ValidationEvidence,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ParentEvidence {
    root: PathBuf,
    git_dir: PathBuf,
    common: PathBuf,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileEvidence {
    digest: ContentHash,
    executable: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidationEvidence {
    policy: String,
    program: PathBuf,
    cwd: PathBuf,
    timeout: TimeoutEvidence,
    patch_digest: ContentHash,
    status: StatusEvidence,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimeoutEvidence {
    secs: u64,
    nanos: u32,
}

impl TimeoutEvidence {
    fn duration(&self) -> Result<Duration, OutputRegistryError> {
        if self.nanos >= 1_000_000_000 || (self.secs == 0 && self.nanos == 0) {
            return Err(OutputRegistryError::InvalidEvidence);
        }
        Ok(Duration::new(self.secs, self.nanos))
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
enum StatusEvidence {
    Code(i32),
    Signal(i32),
}

impl StoredOutput {
    fn capture(
        id: ChildOutputId,
        output: &ChildOutput,
        policy: HostValidationPolicyId,
        limits: OutputRegistryLimits,
    ) -> Result<Self, OutputRegistryError> {
        let complete_bytes = output
            .patch
            .len()
            .saturating_add(output.validation.stdout.len())
            .saturating_add(output.validation.stderr.len());
        if complete_bytes > limits.record_bytes() {
            return Err(OutputRegistryError::Bounds);
        }
        let timeout = output
            .validation
            .command
            .timeout
            .ok_or(OutputRegistryError::InvalidEvidence)?;
        let evidence = Evidence {
            id: id.as_str().to_owned(),
            base: output.base.0.clone(),
            source_revision: output.source_revision.0.clone(),
            workspace: output.workspace.clone(),
            parent: ParentEvidence {
                root: output.parent.root.clone(),
                git_dir: output.parent.git_dir.clone(),
                common: output.parent.common.clone(),
            },
            patch: output.patch.clone(),
            postimages: output
                .postimage
                .iter()
                .map(|(path, image)| {
                    (
                        path.clone(),
                        image.as_ref().map(|image| FileEvidence {
                            digest: image.digest,
                            executable: image.executable,
                        }),
                    )
                })
                .collect(),
            validation: ValidationEvidence {
                policy: policy.as_str().to_owned(),
                program: PathBuf::from(&output.validation.command.program),
                cwd: output
                    .validation
                    .command
                    .cwd
                    .clone()
                    .ok_or(OutputRegistryError::InvalidEvidence)?,
                timeout: TimeoutEvidence {
                    secs: timeout.as_secs(),
                    nanos: timeout.subsec_nanos(),
                },
                patch_digest: output.validation.patch_digest,
                status: match output.validation.status {
                    ExitStatus::Code(code) => StatusEvidence::Code(code),
                    ExitStatus::Signal(signal) => StatusEvidence::Signal(signal),
                },
                stdout: output.validation.stdout.clone(),
                stderr: output.validation.stderr.clone(),
            },
        };
        if output.digest != ContentHash::of(&evidence.patch)
            || output.paths != evidence.postimages.keys().cloned().collect()
        {
            return Err(OutputRegistryError::InvalidEvidence);
        }
        let evidence_digest = evidence.digest(limits.record_bytes())?;
        Ok(Self {
            evidence,
            evidence_digest,
        })
    }

    fn validate(&self, limits: OutputRegistryLimits) -> Result<(), OutputRegistryError> {
        ChildOutputId::new(self.evidence.id.clone())?;
        HostValidationPolicyId::new(self.evidence.validation.policy.clone())?;
        let evidence = &self.evidence;
        super::validate_revision(&evidence.base).map_err(|_| OutputRegistryError::InvalidEvidence)?;
        super::validate_revision(&evidence.source_revision).map_err(|_| OutputRegistryError::InvalidEvidence)?;
        for path in [
            &evidence.workspace,
            &evidence.parent.root,
            &evidence.parent.git_dir,
            &evidence.parent.common,
            &evidence.validation.cwd,
        ] {
            if !path.is_absolute()
                || path
                    .components()
                    .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
                || path.to_str().is_none_or(|text| text.contains('\0'))
            {
                return Err(OutputRegistryError::InvalidEvidence);
            }
        }
        if evidence.workspace == evidence.parent.root
            || evidence.validation.cwd != evidence.workspace
            || evidence.validation.timeout.duration().is_err()
            || evidence.validation.program.as_os_str().is_empty()
            || evidence
                .validation
                .program
                .to_str()
                .is_none_or(|text| text.contains('\0'))
            || ContentHash::of(&evidence.patch) != evidence.validation.patch_digest
            || evidence.digest(limits.record_bytes())? != self.evidence_digest
        {
            return Err(OutputRegistryError::InvalidEvidence);
        }
        for path in evidence.postimages.keys() {
            super::relative_path(path.to_str().ok_or(OutputRegistryError::InvalidEvidence)?.as_bytes())
                .map_err(|_| OutputRegistryError::InvalidEvidence)?;
        }
        encode_bounded(self, limits.record_bytes())?;
        Ok(())
    }

    fn receipt(&self) -> Result<OutputReceipt, OutputRegistryError> {
        Ok(OutputReceipt {
            id: ChildOutputId::new(self.evidence.id.clone())?,
            patch_digest: self.evidence.validation.patch_digest,
            evidence_digest: self.evidence_digest,
        })
    }

    fn reopen(self) -> Result<RetainedChildOutput, OutputRegistryError> {
        let receipt = self.receipt()?;
        let evidence = self.evidence;
        let parent_identity = super::Workspace {
            root: evidence.parent.root.clone(),
            git_dir: evidence.parent.git_dir,
            common: evidence.parent.common,
        };
        Ok(RetainedChildOutput {
            receipt,
            base: GitRevision(evidence.base),
            source_revision: GitRevision(evidence.source_revision),
            workspace: evidence.workspace,
            parent: evidence.parent.root,
            patch: evidence.patch,
            postimages: evidence
                .postimages
                .into_iter()
                .map(|(path, image)| {
                    (
                        path,
                        image.map(|image| RetainedFileImage {
                            digest: image.digest,
                            executable: image.executable,
                        }),
                    )
                })
                .collect(),
            validation: RetainedValidationEvidence {
                policy: HostValidationPolicyId::new(evidence.validation.policy)?,
                program: evidence.validation.program,
                cwd: evidence.validation.cwd,
                timeout: evidence.validation.timeout.duration()?,
                patch_digest: evidence.validation.patch_digest,
                status: match evidence.validation.status {
                    StatusEvidence::Code(code) => ExitStatus::Code(code),
                    StatusEvidence::Signal(signal) => ExitStatus::Signal(signal),
                },
                stdout: evidence.validation.stdout,
                stderr: evidence.validation.stderr,
            },
            parent_identity,
            seal: Arc::new(()),
        })
    }
}

impl Evidence {
    fn digest(&self, limit: usize) -> Result<ContentHash, OutputRegistryError> {
        Ok(ContentHash::of(&encode_bounded(&(1u32, self), limit)?))
    }
}

impl RetainedChildOutput {
    fn with_evidence<T>(&self, f: impl FnOnce(&OutputEvidence<'_>) -> T) -> T {
        let paths: BTreeSet<_> = self.postimages.keys().cloned().collect();
        let postimage = self
            .postimages
            .iter()
            .map(|(path, image)| {
                (
                    path.clone(),
                    image.as_ref().map(|image| super::FileImage {
                        digest: image.digest,
                        executable: image.executable,
                    }),
                )
            })
            .collect();
        f(&OutputEvidence {
            base: &self.base,
            parent: &self.parent_identity,
            patch: &self.patch,
            digest: self.receipt.patch_digest,
            paths: &paths,
            postimage: &postimage,
            seal: &self.seal,
            validated: self.validation.status.is_success(),
        })
    }
}

fn encode_bounded(value: &impl Serialize, limit: usize) -> Result<Vec<u8>, OutputRegistryError> {
    struct BoundedBytes {
        bytes: Vec<u8>,
        limit: usize,
        exceeded: bool,
    }
    impl std::io::Write for BoundedBytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                self.exceeded = true;
                return Err(std::io::Error::other("evidence budget exceeded"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = BoundedBytes {
        bytes: Vec::new(),
        limit,
        exceeded: false,
    };
    if serde_json::to_writer(&mut output, value).is_err() {
        return Err(if output.exceeded {
            OutputRegistryError::Bounds
        } else {
            OutputRegistryError::InvalidEvidence
        });
    }
    Ok(output.bytes)
}

fn host_error(error: HostFailureError) -> OutputRegistryError {
    match error {
        HostFailureError::Symlink | HostFailureError::WrongKind | HostFailureError::PermissionDenied => {
            OutputRegistryError::UnsafePath
        }
        HostFailureError::TooLarge => OutputRegistryError::Bounds,
        _ => OutputRegistryError::Storage,
    }
}

fn durable_error(error: DurableError) -> OutputRegistryError {
    match error {
        DurableError::PathUnsafe | DurableError::PermissionsUnsupported | DurableError::AccessDenied => {
            OutputRegistryError::UnsafePath
        }
        DurableError::Indeterminate(_) => OutputRegistryError::Indeterminate,
        DurableError::NotWritten(error) | DurableError::Host(error) => host_error(error),
    }
}

fn integration_error(error: ChildOutputError) -> OutputRegistryError {
    match error {
        ChildOutputError::AuthorityRequired => OutputRegistryError::AuthorityRequired,
        ChildOutputError::UnsafePath => OutputRegistryError::UnsafePath,
        ChildOutputError::IndeterminateMutation => OutputRegistryError::Indeterminate,
        ChildOutputError::Conflict | ChildOutputError::StaleBase => OutputRegistryError::Conflict,
        _ => OutputRegistryError::InvalidEvidence,
    }
}
