//! Host backend for the `check-receipts` import of the `check-tool` world.
//!
//! The person declares checks; the host serves that list, the identity of
//! each check's program, and one receipt per check from a store the embedding
//! chooses. The guest decides whether a receipt still applies, but it cannot
//! widen what runs: [`declared_command_policy`] lets the `process` import
//! start exactly a declared command and nothing else.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wasmtime::component::{Accessor, HasSelf, Linker};

use crate::process_service::ProcessRequest;

/// Generated guest contract for the `check-tool` world.
#[allow(missing_docs)]
pub mod bindings;

use crate::tool_types::trogonstack::trogonai_tool::types::ContentHash;
use bindings::trogonstack::trogonai_tool::check_receipts as wit;

mod constants;
use constants::{DIGEST_BYTES, MAX_PROGRAM_BYTES, RECEIPT_VERSION};
pub use constants::{MAX_CHECK_TIMEOUT, MAX_RECEIPT_OUTPUT_BYTES};

type CheckData = HasSelf<CheckService>;

/// One check as the person declared it, after the host validated it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredCheck {
    /// The name the model calls it by.
    pub name: String,
    /// What it verifies, for the model.
    pub description: String,
    /// The absolute executable path the host runs.
    pub program: PathBuf,
    /// The arguments, passed as given.
    pub args: Vec<String>,
    /// Workspace-relative files the result depends on.
    pub inputs: Vec<String>,
    /// How long the check may run.
    pub timeout: Duration,
}

/// Why a declaration was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeclaredCheckError {
    /// The name is empty or not made of ASCII letters, digits, `-` and `_`.
    #[error("check name {0:?} must be 1-64 ASCII letters, digits, `-` or `_`")]
    Name(String),
    /// Two checks share a name.
    #[error("check {0:?} is declared twice")]
    Duplicate(String),
    /// The program is not an absolute path.
    #[error("check {0:?} must name its program by absolute path")]
    RelativeProgram(String),
    /// An input leaves the workspace or is not a plain relative path.
    #[error("check {name:?} input {input:?} must be a relative path inside the workspace")]
    Input {
        /// The check.
        name: String,
        /// The input as declared.
        input: String,
    },
    /// The check declares no input, so no receipt could ever apply to it.
    #[error("check {0:?} declares no inputs")]
    NoInputs(String),
}

/// The checks one workspace may run, in declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckCatalog(Vec<DeclaredCheck>);

impl CheckCatalog {
    /// Validates `checks` into a catalog.
    pub fn new(checks: Vec<DeclaredCheck>) -> Result<Self, DeclaredCheckError> {
        let mut seen = std::collections::BTreeSet::new();
        for check in &checks {
            let valid_name = !check.name.is_empty()
                && check.name.len() <= 64
                && check
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
            if !valid_name {
                return Err(DeclaredCheckError::Name(check.name.clone()));
            }
            if !seen.insert(check.name.as_str()) {
                return Err(DeclaredCheckError::Duplicate(check.name.clone()));
            }
            if !check.program.is_absolute() {
                return Err(DeclaredCheckError::RelativeProgram(check.name.clone()));
            }
            if check.inputs.is_empty() {
                return Err(DeclaredCheckError::NoInputs(check.name.clone()));
            }
            for input in &check.inputs {
                if !is_contained_relative(input) {
                    return Err(DeclaredCheckError::Input {
                        name: check.name.clone(),
                        input: input.clone(),
                    });
                }
            }
        }
        Ok(Self(checks))
    }

    /// Whether no check is declared.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The checks, in declaration order.
    #[must_use]
    pub fn checks(&self) -> &[DeclaredCheck] {
        &self.0
    }

    fn get(&self, name: &str) -> Option<&DeclaredCheck> {
        self.0.iter().find(|check| check.name == name)
    }
}

fn is_contained_relative(input: &str) -> bool {
    let path = Path::new(input);
    !input.is_empty()
        && path.is_relative()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

/// Where receipts are kept: one per check, replaced on each save.
///
/// Values are opaque to the store. A store that cannot be read behaves as
/// empty for reuse, which only costs a rerun.
pub trait CheckReceiptStore: Send + Sync {
    /// The receipt last saved for `check`.
    fn find(&self, check: &str) -> std::io::Result<Option<Vec<u8>>>;
    /// Replaces the receipt for `check`.
    fn save(&self, check: &str, receipt: &[u8]) -> std::io::Result<()>;
}

/// Receipts held for the life of the value, for tests and one-shot hosts.
#[derive(Debug, Default)]
pub struct MemoryCheckReceipts(Mutex<BTreeMap<String, Vec<u8>>>);

impl CheckReceiptStore for MemoryCheckReceipts {
    fn find(&self, check: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(check)
            .cloned())
    }

    fn save(&self, check: &str, receipt: &[u8]) -> std::io::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(check.to_owned(), receipt.to_vec());
        Ok(())
    }
}

/// Receipts kept as one file per check under a directory, so they survive the
/// process. A save writes a sibling file and renames it into place, so a
/// reader sees the old receipt or the new one, never a torn one.
#[derive(Clone, Debug)]
pub struct DirectoryCheckReceipts {
    directory: PathBuf,
}

impl DirectoryCheckReceipts {
    /// Keeps receipts under `directory`, created private on first save.
    #[must_use]
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn path(&self, check: &str) -> PathBuf {
        // Names are validated to a portable alphabet, so they are safe file names.
        self.directory.join(format!("{check}.json"))
    }
}

impl CheckReceiptStore for DirectoryCheckReceipts {
    fn find(&self, check: &str) -> std::io::Result<Option<Vec<u8>>> {
        match std::fs::read(self.path(check)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn save(&self, check: &str, receipt: &[u8]) -> std::io::Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.directory)?;
        let target = self.path(check);
        // Unique per process and per save, so two saves never share a sibling.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let temporary = self.directory.join(format!(
            ".{check}.{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = std::fs::File::create(&temporary)?;
        let temporary = TemporaryReceipt { path: Some(temporary) };
        file.write_all(receipt)?;
        file.sync_all()?;
        drop(file);
        temporary.rename_to(&target)
    }
}

/// A receipt not yet in place, removed on drop unless it was renamed.
struct TemporaryReceipt {
    path: Option<PathBuf>,
}

impl TemporaryReceipt {
    fn rename_to(mut self, target: &Path) -> std::io::Result<()> {
        if let Some(path) = &self.path {
            std::fs::rename(path, target)?;
        }
        self.path = None;
        Ok(())
    }
}

impl Drop for TemporaryReceipt {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// What the host lets `check-tool` components run and remember.
#[derive(Clone)]
pub struct CheckAdmission {
    /// The declared checks.
    pub catalog: Arc<CheckCatalog>,
    /// Where their receipts are kept.
    pub receipts: Arc<dyn CheckReceiptStore>,
}

impl std::fmt::Debug for CheckAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckAdmission")
            .field("catalog", &self.catalog)
            .finish_non_exhaustive()
    }
}

/// Per-store service for the guest's `check-receipts` import.
pub struct CheckService {
    admission: Option<CheckAdmission>,
}

impl CheckService {
    /// A service that declares no check and keeps nothing.
    #[must_use]
    pub fn denied() -> Self {
        Self { admission: None }
    }

    /// A service that serves `admission`.
    #[must_use]
    pub fn admitted(admission: CheckAdmission) -> Self {
        Self {
            admission: Some(admission),
        }
    }

    fn check(&self, name: &str) -> Result<(DeclaredCheck, CheckAdmission), wit::ReceiptError> {
        let admission = self.admission.clone().ok_or(wit::ReceiptError::UnknownCheck)?;
        let check = admission
            .catalog
            .get(name)
            .cloned()
            .ok_or(wit::ReceiptError::UnknownCheck)?;
        Ok((check, admission))
    }
}

/// Policy for a check's process: exactly one declared command.
///
/// The guest must name a declared program by the same absolute path, with
/// the same arguments, in the workspace root, with no extra environment and
/// no input. Anything else is refused before it spawns.
pub fn declared_command_policy(catalog: Arc<CheckCatalog>) -> impl Fn(&ProcessRequest) -> bool + Send + Sync + 'static {
    move |request| {
        catalog.checks().iter().any(|check| {
            Path::new(&request.program) == check.program
                && request.args == check.args
                && request.cwd.is_none()
                && request.env.is_empty()
                && !request.has_input
        })
    }
}

/// Adds only the `check-receipts` import to a role linker.
pub fn add_to_linker<T: Send>(linker: &mut Linker<T>, get: fn(&mut T) -> &mut CheckService) -> wasmtime::Result<()> {
    wit::add_to_linker::<T, CheckData>(linker, get)
}

impl wit::Host for CheckService {
    fn declared(&mut self) -> Vec<wit::DeclaredCheck> {
        let Some(admission) = &self.admission else {
            return Vec::new();
        };
        admission
            .catalog
            .checks()
            .iter()
            .map(|check| wit::DeclaredCheck {
                name: check.name.clone(),
                description: check.description.clone(),
                program: check.program.to_string_lossy().into_owned(),
                args: check.args.clone(),
                inputs: check.inputs.clone(),
                timeout_millis: u64::try_from(check.timeout.min(MAX_CHECK_TIMEOUT).as_millis()).unwrap_or(u64::MAX),
            })
            .collect()
    }
}

impl<T: Send> wit::HostWithStore<T> for CheckData {
    fn program_identity(
        accessor: &Accessor<T, Self>,
        check: String,
    ) -> impl Future<Output = Result<ContentHash, wit::ReceiptError>> + Send {
        let found = accessor.with(|mut access| access.get().check(&check));
        async move {
            let (check, _) = found?;
            let program = check.program.clone();
            tokio::task::spawn_blocking(move || program_digest(&program))
                .await
                .map_err(|_| unavailable("the program could not be read"))?
        }
    }

    fn find(
        accessor: &Accessor<T, Self>,
        check: String,
    ) -> impl Future<Output = Result<Option<wit::Receipt>, wit::ReceiptError>> + Send {
        let found = accessor.with(|mut access| access.get().check(&check));
        async move {
            let (check, admission) = found?;
            let name = check.name.clone();
            let stored = tokio::task::spawn_blocking(move || admission.receipts.find(&name))
                .await
                .map_err(|_| unavailable("the receipt store could not be read"))?;
            // An unreadable or malformed receipt is no receipt: reuse is only
            // ever an optimisation, and the check runs instead.
            Ok(stored.ok().flatten().and_then(|bytes| decode_receipt(&bytes)))
        }
    }

    fn save(
        accessor: &Accessor<T, Self>,
        check: String,
        receipt: wit::Receipt,
    ) -> impl Future<Output = Result<(), wit::ReceiptError>> + Send {
        let found = accessor.with(|mut access| access.get().check(&check));
        async move {
            let (check, admission) = found?;
            if receipt.fingerprint.sha256.len() != DIGEST_BYTES {
                return Err(unavailable("a receipt fingerprint is a 32-byte digest"));
            }
            let bytes = encode_receipt(&receipt);
            let name = check.name.clone();
            tokio::task::spawn_blocking(move || admission.receipts.save(&name, &bytes))
                .await
                .map_err(|_| unavailable("the receipt store could not be written"))?
                .map_err(|_| unavailable("the receipt store could not be written"))
        }
    }
}

fn unavailable(reason: &str) -> wit::ReceiptError {
    wit::ReceiptError::Unavailable(reason.to_owned())
}

fn program_digest(program: &Path) -> Result<ContentHash, wit::ReceiptError> {
    let missing = || unavailable("the check's program is not available");
    let resolved = program.canonicalize().map_err(|_| missing())?;
    let metadata = std::fs::metadata(&resolved).map_err(|_| missing())?;
    if !metadata.is_file() || metadata.len() > MAX_PROGRAM_BYTES {
        return Err(missing());
    }
    let mut file = std::fs::File::open(&resolved).map_err(|_| missing())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer).map_err(|_| missing())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(ContentHash {
        sha256: hasher.finalize().to_vec(),
    })
}

/// A receipt as a store keeps it.
#[derive(Serialize, Deserialize)]
struct StoredReceipt {
    version: u64,
    fingerprint: String,
    exit_code: i32,
    output: String,
}

#[expect(
    clippy::expect_used,
    reason = "a struct of numbers and strings always serializes as JSON"
)]
fn encode_receipt(receipt: &wit::Receipt) -> Vec<u8> {
    let mut output = receipt.output.clone();
    if output.len() > MAX_RECEIPT_OUTPUT_BYTES {
        let mut end = MAX_RECEIPT_OUTPUT_BYTES;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
    }
    serde_json::to_vec(&StoredReceipt {
        version: RECEIPT_VERSION,
        fingerprint: hex(&receipt.fingerprint.sha256),
        exit_code: receipt.exit_code,
        output,
    })
    .expect("a receipt is representable as JSON")
}

fn decode_receipt(bytes: &[u8]) -> Option<wit::Receipt> {
    let stored: StoredReceipt = serde_json::from_slice(bytes).ok()?;
    if stored.version != RECEIPT_VERSION {
        return None;
    }
    let fingerprint = unhex(&stored.fingerprint)?;
    if fingerprint.len() != DIGEST_BYTES {
        return None;
    }
    Some(wit::Receipt {
        fingerprint: ContentHash { sha256: fingerprint },
        exit_code: stored.exit_code,
        output: stored.output,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(text.get(index..index + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests;
