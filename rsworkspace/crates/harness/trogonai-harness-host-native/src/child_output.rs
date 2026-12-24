//! Reviewable Git child output with separately admitted parent integration.

pub mod durable;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt as _;
#[cfg(unix)]
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use trogonai_harness_host::{CancelToken, Command, ExitStatus, ParentEnvironment, ProcessOutput};
use trogonai_harness_types::ContentHash;

use crate::process::{Escalation, ended, leader_exited, own_group, program, signal_group};

/// Resource bounds for every Git and validation operation.
#[derive(Debug, Clone, Copy)]
pub struct ChildOutputLimits {
    /// Maximum complete patch size; exceeding it refuses capture.
    pub patch_bytes: usize,
    /// Maximum combined stdout and stderr per process.
    pub process_output_bytes: usize,
    /// Maximum elapsed time for one capture or integration operation.
    pub wall_time: Duration,
}

/// A full revision supplied by the host and checked against the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRevision(String);

impl GitRevision {
    /// Wraps an expected revision; capture must validate it before use.
    pub fn expected(revision: impl Into<String>) -> Self {
        Self(revision.into())
    }

    /// The full object identity.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Host-selected workspaces and validation, never a child's claimed test result.
#[derive(Debug, Clone)]
pub struct CaptureRequest {
    /// Parent checkout that must remain unchanged during capture.
    pub parent: PathBuf,
    /// Distinct child worktree in the same repository.
    pub child: PathBuf,
    /// Exact parent revision from which the child output is reviewed.
    pub base: GitRevision,
    /// Admitted validation command, with an explicitly cleared environment.
    pub validation: Command,
}

/// Actual host execution bound to the captured patch.
#[derive(Debug)]
pub struct ValidationReceipt {
    /// Exact admitted command with the actual workspace and effective timeout.
    pub command: Command,
    /// Digest of the exact validated patch bytes.
    pub patch_digest: ContentHash,
    /// Actual validation process status, including unsuccessful validation.
    pub status: ExitStatus,
    /// Complete bounded stdout, retained without interpreting it as authority.
    pub stdout: Vec<u8>,
    /// Complete bounded stderr.
    pub stderr: Vec<u8>,
}

/// Immutable captured evidence. Construction and integration remain host-owned.
#[derive(Debug)]
pub struct ChildOutput {
    base: GitRevision,
    source_revision: GitRevision,
    workspace: PathBuf,
    patch: Vec<u8>,
    digest: ContentHash,
    validation: ValidationReceipt,
    parent: Workspace,
    paths: BTreeSet<PathBuf>,
    postimage: BTreeMap<PathBuf, Option<FileImage>>,
    seal: Arc<()>,
}

impl ChildOutput {
    fn evidence(&self) -> OutputEvidence<'_> {
        OutputEvidence {
            base: &self.base,
            parent: &self.parent,
            patch: &self.patch,
            digest: self.digest,
            paths: &self.paths,
            postimage: &self.postimage,
            seal: &self.seal,
            validated: self.validation.status.is_success(),
        }
    }

    /// Parent revision reviewed at capture.
    pub fn base(&self) -> &GitRevision {
        &self.base
    }

    /// Child HEAD at capture, separately from its uncommitted edits.
    pub fn source_revision(&self) -> &GitRevision {
        &self.source_revision
    }

    /// Canonical isolated child workspace identity.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Complete binary-capable Git patch, never a display truncation.
    pub fn patch(&self) -> &[u8] {
        &self.patch
    }

    /// SHA-256 of the full patch.
    pub fn digest(&self) -> ContentHash {
        self.digest
    }

    /// Actual validation of this output.
    pub fn validation(&self) -> &ValidationReceipt {
        &self.validation
    }
}

/// Opaque explicit host approval bound to one parent, preimage and output digest.
#[derive(Debug)]
pub struct IntegrationAuthority {
    parent: Workspace,
    preimage: ContentHash,
    digest: ContentHash,
    seal: Arc<()>,
}

/// Evidence that application changed working files without committing them.
#[derive(Debug)]
pub struct IntegrationReceipt {
    /// The exact reviewed output that was applied.
    pub output_digest: ContentHash,
}

/// Actionable refusals; none authorizes destructive recovery or publication.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ChildOutputError {
    /// The selected executable or filesystem operation failed.
    #[error("native child output operation failed")]
    OperationFailed,
    /// A Git command refused the requested operation.
    #[error("Git refused the child output operation")]
    GitFailed,
    /// A revision was not a full hexadecimal commit identity.
    #[error("invalid full commit identity")]
    InvalidRevision,
    /// Repository transforms cannot be captured without executing extra programs.
    #[error("repository transforms are unsupported")]
    UnsupportedRepository,
    /// Application started, but its complete effects could not be established.
    #[error("parent mutation is indeterminate; inspect without automatic retry or rollback")]
    IndeterminateMutation,
    /// Approval is absent, mismatched, or no longer current.
    #[error("explicit integration authority required")]
    AuthorityRequired,
    /// Parent HEAD changed after capture.
    #[error("parent base revision changed")]
    StaleBase,
    /// Parent files or index no longer match the reviewed preimage.
    #[error("parent preimage conflicts with reviewed output")]
    Conflict,
    /// Extra output cannot yet be represented without loss.
    #[error("untracked or ignored child output is unsupported")]
    UnsupportedOutput,
    /// Workspaces, symlinks, or patch paths cross the admitted boundary.
    #[error("unsafe workspace or output path")]
    UnsafePath,
    /// Validation attempted to inherit an unapproved environment.
    #[error("validation environment must be explicitly approved")]
    UnsafeEnvironment,
    /// The patch does not fit; partial evidence is never accepted.
    #[error("patch byte limit exceeded")]
    PatchLimit,
    /// A process exceeded its combined output budget.
    #[error("process output limit exceeded")]
    OutputLimit,
    /// The operation exceeded its total time budget.
    #[error("child output operation timed out")]
    TimedOut,
    /// The host cancelled the operation without discarding child files.
    #[error("child output operation cancelled")]
    Cancelled,
    /// Validation did not succeed or changed the captured output.
    #[error("validation does not admit this output")]
    ValidationRejected,
}

/// Native VCS capability selected by trusted host composition.
#[derive(Debug)]
pub struct NativeChildOutputs {
    git: PathBuf,
    limits: ChildOutputLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Workspace {
    root: PathBuf,
    git_dir: PathBuf,
    common: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
struct FileImage {
    digest: ContentHash,
    executable: bool,
}

struct OutputEvidence<'a> {
    base: &'a GitRevision,
    parent: &'a Workspace,
    patch: &'a [u8],
    digest: ContentHash,
    paths: &'a BTreeSet<PathBuf>,
    postimage: &'a BTreeMap<PathBuf, Option<FileImage>>,
    seal: &'a Arc<()>,
    validated: bool,
}

struct Operation {
    started: Instant,
    window: Duration,
    cancel: CancelToken,
    controls: RefCell<Vec<ControlRepository>>,
    workspaces: RefCell<BTreeMap<PathBuf, Workspace>>,
    heads: RefCell<BTreeMap<PathBuf, GitRevision>>,
}

struct ControlRepository(PathBuf);

impl Drop for ControlRepository {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

static NEXT_CONTROL: AtomicU64 = AtomicU64::new(0);

impl Operation {
    fn remaining(&self) -> Result<Duration, ChildOutputError> {
        if self.cancel.is_cancelled() {
            return Err(ChildOutputError::Cancelled);
        }
        self.window
            .checked_sub(self.started.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or(ChildOutputError::TimedOut)
    }
}

impl NativeChildOutputs {
    /// Installs an approved Git executable and bounded operation policy.
    pub fn new(git: PathBuf, limits: ChildOutputLimits) -> Self {
        Self { git, limits }
    }

    fn operation(&self, cancel: CancelToken) -> Operation {
        Operation {
            started: Instant::now(),
            window: self.limits.wall_time,
            cancel,
            controls: RefCell::new(Vec::new()),
            workspaces: RefCell::new(BTreeMap::new()),
            heads: RefCell::new(BTreeMap::new()),
        }
    }

    /// Captures committed, staged and unstaged child changes and runs validation.
    /// Validation executes directly on the host; a worktree is not a sandbox.
    pub async fn capture(&self, request: CaptureRequest, cancel: CancelToken) -> Result<ChildOutput, ChildOutputError> {
        let operation = self.operation(cancel);
        operation.remaining()?;
        if request.validation.parent_environment != ParentEnvironment::Cleared {
            return Err(ChildOutputError::UnsafeEnvironment);
        }
        validate_revision(&request.base.0)?;
        let parent = self.workspace(&request.parent, &operation)?;
        let child = self.workspace(&request.child, &operation)?;
        if parent.common != child.common
            || parent.root == child.root
            || parent.git_dir == child.git_dir
            || !child.git_dir.starts_with(parent.common.join("worktrees"))
        {
            return Err(ChildOutputError::UnsafePath);
        }
        if self.head(&parent.root, &operation)? != request.base {
            return Err(ChildOutputError::StaleBase);
        }
        self.git_ok(
            &child.root,
            &["cat-file", "-e", &format!("{}^{{commit}}", request.base.0)],
            &operation,
        )?;
        self.git_ok(
            &child.root,
            &["merge-base", "--is-ancestor", &request.base.0, "HEAD"],
            &operation,
        )?;
        let source_revision = self.head(&child.root, &operation)?;
        let parent_before = self.preimage(&parent, &request.base, &BTreeSet::new(), &operation)?;
        let (patch, paths) = self.child_patch(&child, &request.base, &operation)?;
        let postimage = self.file_images(&child.root, &paths, &operation)?;
        let digest = ContentHash::of(&patch);
        let mut command = request.validation;
        command.cwd = Some(child.root.clone());
        command.timeout = Some(
            command
                .timeout
                .unwrap_or(self.limits.wall_time)
                .min(operation.remaining()?),
        );
        let actual_command = command.clone();
        let validated = run(command, &operation, self.limits.process_output_bytes)?;
        let (after, after_paths) =
            self.child_patch(&child, &request.base, &operation)
                .map_err(|error| match error {
                    ChildOutputError::UnsupportedOutput | ChildOutputError::UnsafePath => {
                        ChildOutputError::ValidationRejected
                    }
                    other => other,
                })?;
        if after != patch
            || paths != after_paths
            || self.head(&child.root, &operation)? != source_revision
            || self.workspace(&child.root, &operation)? != child
            || self.file_images(&child.root, &paths, &operation)? != postimage
            || self.preimage(&parent, &request.base, &BTreeSet::new(), &operation)? != parent_before
        {
            return Err(ChildOutputError::ValidationRejected);
        }
        operation.remaining()?;
        Ok(ChildOutput {
            base: request.base,
            source_revision,
            workspace: child.root,
            patch,
            digest,
            paths,
            postimage,
            parent,
            seal: Arc::new(()),
            validation: ValidationReceipt {
                command: actual_command,
                patch_digest: digest,
                status: validated.status,
                stdout: validated.stdout,
                stderr: validated.stderr,
            },
        })
    }

    /// Closes child work while retaining the worktree and unapplied evidence.
    pub async fn close(&self, _output: &ChildOutput) -> Result<(), ChildOutputError> {
        Ok(())
    }

    /// Trusted host approval of this exact reviewed digest and parent preimage.
    ///
    /// A child completion or serialized request must never invoke this boundary
    /// without the embedding host's explicit integration admission.
    pub async fn admit_integration(
        &self,
        parent: &Path,
        output: &ChildOutput,
        reviewed_digest: ContentHash,
    ) -> Result<IntegrationAuthority, ChildOutputError> {
        self.admit_evidence(parent, &output.evidence(), reviewed_digest)
    }

    fn admit_evidence(
        &self,
        parent: &Path,
        output: &OutputEvidence<'_>,
        reviewed_digest: ContentHash,
    ) -> Result<IntegrationAuthority, ChildOutputError> {
        if output.digest != reviewed_digest {
            return Err(ChildOutputError::AuthorityRequired);
        }
        if !output.validated {
            return Err(ChildOutputError::ValidationRejected);
        }
        let operation = self.operation(CancelToken::new());
        let workspace = self.workspace(parent, &operation)?;
        if &workspace != output.parent {
            return Err(ChildOutputError::AuthorityRequired);
        }
        let preimage = self.preimage(&workspace, output.base, output.paths, &operation)?;
        self.check_patch(&workspace.root, output, &operation)?;
        Ok(IntegrationAuthority {
            parent: workspace,
            preimage,
            digest: reviewed_digest,
            seal: Arc::clone(output.seal),
        })
    }

    /// Applies only with current matching authority and exact base/preimage.
    /// Leaves HEAD, refs and index unchanged and never removes child output.
    /// A failure after mutation starts is indeterminate and never rolled back.
    pub async fn apply(
        &self,
        parent: &Path,
        output: &ChildOutput,
        authority: Option<&IntegrationAuthority>,
    ) -> Result<IntegrationReceipt, ChildOutputError> {
        self.apply_evidence(parent, &output.evidence(), authority)
    }

    fn apply_evidence(
        &self,
        parent: &Path,
        output: &OutputEvidence<'_>,
        authority: Option<&IntegrationAuthority>,
    ) -> Result<IntegrationReceipt, ChildOutputError> {
        let authority = authority.ok_or(ChildOutputError::AuthorityRequired)?;
        if authority.digest != output.digest
            || !Arc::ptr_eq(&authority.seal, output.seal)
            || parent != authority.parent.root
        {
            return Err(ChildOutputError::AuthorityRequired);
        }
        let operation = self.operation(CancelToken::new());
        let workspace = self.workspace(parent, &operation)?;
        if workspace != authority.parent {
            return Err(ChildOutputError::AuthorityRequired);
        }
        if self.preimage(&workspace, output.base, output.paths, &operation)? != authority.preimage {
            return Err(ChildOutputError::Conflict);
        }
        self.check_patch(parent, output, &operation)?;
        if self.preimage(&workspace, output.base, output.paths, &operation)? != authority.preimage {
            return Err(ChildOutputError::Conflict);
        }
        if !output.patch.is_empty() {
            let mut command =
                self.unfiltered_command(parent, &["apply", "--binary", "--whitespace=nowarn", "-"], &operation)?;
            command.stdin = Some(output.patch.to_vec());
            let applied = run(command, &operation, self.limits.process_output_bytes)
                .map_err(|_| ChildOutputError::IndeterminateMutation)?;
            if !applied.status.is_success() {
                return Err(ChildOutputError::IndeterminateMutation);
            }
        }
        self.verify_application(&workspace, output, authority, &operation)
            .map_err(|_| ChildOutputError::IndeterminateMutation)?;
        Ok(IntegrationReceipt {
            output_digest: output.digest,
        })
    }

    fn check_patch(
        &self,
        parent: &Path,
        output: &OutputEvidence<'_>,
        operation: &Operation,
    ) -> Result<(), ChildOutputError> {
        if output.patch.is_empty() {
            return Ok(());
        }
        let mut command = self.unfiltered_command(
            parent,
            &["apply", "--check", "--binary", "--whitespace=nowarn", "-"],
            operation,
        )?;
        command.stdin = Some(output.patch.to_vec());
        let checked = run(command, operation, self.limits.process_output_bytes)?;
        if checked.status.is_success() {
            Ok(())
        } else {
            Err(ChildOutputError::Conflict)
        }
    }

    fn git_command(&self, root: &Path, args: &[&str]) -> Result<Command, ChildOutputError> {
        let executable = self
            .git
            .to_str()
            .filter(|_| self.git.is_absolute())
            .ok_or(ChildOutputError::UnsafePath)?;
        let mut command = Command::new(executable).current_dir(root).with_only(BTreeMap::from([
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_ATTR_NOSYSTEM".into(), "1".into()),
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("GIT_NO_REPLACE_OBJECTS".into(), "1".into()),
            ("GIT_NO_LAZY_FETCH".into(), "1".into()),
            // Git before 2.44 ignores `GIT_NO_LAZY_FETCH` and fetches a partial
            // clone's missing objects through whichever transport the
            // repository's config names. An empty allow-list outranks every
            // `protocol.*.allow` that config can set, and child gits inherit it.
            ("GIT_ALLOW_PROTOCOL".into(), String::new()),
            ("GIT_OPTIONAL_LOCKS".into(), "0".into()),
            ("LC_ALL".into(), "C".into()),
        ]));
        for option in [
            "core.fsmonitor=false",
            "core.hooksPath=/dev/null",
            "core.attributesFile=/dev/null",
            "core.pager=cat",
            "diff.external=",
            "diff.mnemonicPrefix=false",
            "diff.noprefix=false",
            "diff.srcPrefix=a/",
            "diff.dstPrefix=b/",
            "core.quotePath=true",
            "core.safecrlf=false",
        ] {
            command = command.arg("-c").arg(option);
        }
        command.args.extend(args.iter().map(|arg| (*arg).to_owned()));
        Ok(command)
    }

    fn unfiltered_command(
        &self,
        root: &Path,
        args: &[&str],
        operation: &Operation,
    ) -> Result<Command, ChildOutputError> {
        let workspace = operation
            .workspaces
            .borrow()
            .get(root)
            .cloned()
            .ok_or(ChildOutputError::UnsafePath)?;
        let head = operation
            .heads
            .borrow()
            .get(root)
            .cloned()
            .ok_or(ChildOutputError::UnsafePath)?;
        let index = workspace.git_dir.join("index");
        safe_absolute(&index)?;
        let index = bounded_file(&index, self.limits.process_output_bytes)?;
        let control = self.control_repository(&head, &index, operation)?;
        let objects = workspace.common.join("objects");
        safe_absolute(&objects)?;
        if !objects.is_dir() {
            return Err(ChildOutputError::UnsafePath);
        }
        let mut command = self.git_command(root, args)?;
        // Conversion-capable Git processes must never load mutable source config.
        for (key, value) in [
            ("GIT_DIR", control.0.as_path()),
            ("GIT_COMMON_DIR", control.0.as_path()),
            ("GIT_WORK_TREE", root),
            ("GIT_INDEX_FILE", control.0.join("index").as_path()),
            ("GIT_OBJECT_DIRECTORY", objects.as_path()),
        ] {
            command.env.insert(
                key.to_owned(),
                value.to_str().ok_or(ChildOutputError::UnsafePath)?.to_owned(),
            );
        }
        operation.controls.borrow_mut().push(control);
        Ok(command)
    }

    fn control_repository(
        &self,
        head: &GitRevision,
        index: &[u8],
        operation: &Operation,
    ) -> Result<ControlRepository, ChildOutputError> {
        let root = fs::canonicalize(std::env::temp_dir()).map_err(|_| ChildOutputError::OperationFailed)?;
        safe_absolute(&root)?;
        let control = loop {
            operation.remaining()?;
            let sequence = NEXT_CONTROL.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("trogonai-child-git-{}-{sequence}", std::process::id()));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => break ControlRepository(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(ChildOutputError::OperationFailed),
            }
        };
        for directory in ["objects", "refs"] {
            fs::create_dir(control.0.join(directory)).map_err(|_| ChildOutputError::OperationFailed)?;
        }
        let config = if head.0.len() == 64 {
            "[core]\nrepositoryformatversion = 1\nbare = false\nfilemode = true\n[extensions]\nobjectformat = sha256\n"
        } else {
            "[core]\nrepositoryformatversion = 0\nbare = false\nfilemode = true\n"
        };
        for (name, bytes) in [
            ("config", config.as_bytes()),
            ("HEAD", format!("{}\n", head.0).as_bytes()),
            ("index", index),
        ] {
            fs::write(control.0.join(name), bytes).map_err(|_| ChildOutputError::OperationFailed)?;
        }
        Ok(control)
    }

    fn git_ok(&self, root: &Path, args: &[&str], operation: &Operation) -> Result<Vec<u8>, ChildOutputError> {
        let result = run(
            self.git_command(root, args)?,
            operation,
            self.limits.process_output_bytes,
        )?;
        if !result.status.is_success() {
            return Err(ChildOutputError::GitFailed);
        }
        Ok(result.stdout)
    }

    fn head(&self, root: &Path, operation: &Operation) -> Result<GitRevision, ChildOutputError> {
        let raw = self.git_ok(root, &["rev-parse", "--verify", "HEAD^{commit}"], operation)?;
        let head = text_line(&raw)?.to_owned();
        validate_revision(&head)?;
        let head = GitRevision(head);
        operation.heads.borrow_mut().insert(root.to_owned(), head.clone());
        Ok(head)
    }

    fn workspace(&self, root: &Path, operation: &Operation) -> Result<Workspace, ChildOutputError> {
        operation.remaining()?;
        safe_absolute(root)?;
        if fs::canonicalize(root).map_err(|_| ChildOutputError::UnsafePath)? != root {
            return Err(ChildOutputError::UnsafePath);
        }
        let identity = self.git_ok(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
            operation,
        )?;
        let lines: Vec<_> = std::str::from_utf8(&identity)
            .map_err(|_| ChildOutputError::UnsafePath)?
            .lines()
            .collect();
        let [top, git, common] = lines.as_slice() else {
            return Err(ChildOutputError::UnsafePath);
        };
        if Path::new(top) != root {
            return Err(ChildOutputError::UnsafePath);
        }
        let git_dir = PathBuf::from(git);
        let common = PathBuf::from(common);
        safe_absolute(&git_dir)?;
        safe_absolute(&common)?;
        if fs::canonicalize(&git_dir).map_err(|_| ChildOutputError::UnsafePath)? != git_dir
            || fs::canonicalize(&common).map_err(|_| ChildOutputError::UnsafePath)? != common
        {
            return Err(ChildOutputError::UnsafePath);
        }
        if git_dir != common {
            if git_dir.parent() != Some(common.join("worktrees").as_path()) {
                return Err(ChildOutputError::UnsafePath);
            }
            let backlink = git_dir.join("gitdir");
            safe_absolute(&backlink)?;
            let bytes = bounded_file(&backlink, self.limits.process_output_bytes)?;
            let registered = Path::new(text_line(&bytes)?);
            let registered = if registered.is_absolute() {
                registered.to_owned()
            } else {
                git_dir.join(registered)
            };
            if fs::canonicalize(&registered).map_err(|_| ChildOutputError::UnsafePath)? != root.join(".git") {
                return Err(ChildOutputError::UnsafePath);
            }
        } else if git_dir != root.join(".git") {
            return Err(ChildOutputError::UnsafePath);
        }
        // Attributes can invoke clean filters before a diff. Refuse them rather
        // than granting repository configuration another execution boundary.
        for attributes in [
            common.join("info/attributes"),
            git_dir.join("info/attributes"),
            root.join(".gitattributes"),
        ] {
            if attributes.exists()
                && fs::metadata(attributes)
                    .map_err(|_| ChildOutputError::OperationFailed)?
                    .len()
                    != 0
            {
                return Err(ChildOutputError::UnsupportedRepository);
            }
        }
        let workspace = Workspace {
            root: root.to_owned(),
            git_dir,
            common,
        };
        operation
            .workspaces
            .borrow_mut()
            .insert(root.to_owned(), workspace.clone());
        Ok(workspace)
    }

    fn tracked_paths(
        &self,
        workspace: &Workspace,
        base: &GitRevision,
        operation: &Operation,
    ) -> Result<BTreeSet<PathBuf>, ChildOutputError> {
        let mut paths = BTreeSet::new();
        let tree = self.git_ok(&workspace.root, &["ls-tree", "-r", "-z", &base.0, "--"], operation)?;
        let index = self.git_ok(&workspace.root, &["ls-files", "--stage", "-z", "--"], operation)?;
        for record in tree
            .split(|b| *b == 0)
            .chain(index.split(|b| *b == 0))
            .filter(|r| !r.is_empty())
        {
            let tab = record
                .iter()
                .position(|b| *b == b'\t')
                .ok_or(ChildOutputError::UnsafePath)?;
            let header = std::str::from_utf8(&record[..tab]).map_err(|_| ChildOutputError::UnsafePath)?;
            if !header.starts_with("100644 ") && !header.starts_with("100755 ") {
                return Err(ChildOutputError::UnsafePath);
            }
            let path = relative_path(&record[tab + 1..])?;
            for directory in path.ancestors().skip(1) {
                if workspace.root.join(directory).join(".gitattributes").exists() {
                    return Err(ChildOutputError::UnsupportedRepository);
                }
            }
            if path.file_name().is_some_and(|name| name == ".gitattributes") {
                return Err(ChildOutputError::UnsupportedRepository);
            }
            safe_relative(&workspace.root, &path)?;
            paths.insert(path);
        }
        let flags = self.git_ok(&workspace.root, &["ls-files", "-v", "-z", "--"], operation)?;
        if flags
            .split(|b| *b == 0)
            .filter(|r| !r.is_empty())
            .any(|r| r.first() != Some(&b'H'))
        {
            return Err(ChildOutputError::UnsupportedOutput);
        }
        Ok(paths)
    }

    fn diff(&self, root: &Path, base: &GitRevision, operation: &Operation) -> Result<Vec<u8>, ChildOutputError> {
        let command = self.unfiltered_command(
            root,
            &[
                "diff",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                &base.0,
                "--",
            ],
            operation,
        )?;
        let bound = self.limits.patch_bytes.min(self.limits.process_output_bytes);
        let result = run(command, operation, bound).map_err(|error| {
            if error == ChildOutputError::OutputLimit && self.limits.patch_bytes <= self.limits.process_output_bytes {
                ChildOutputError::PatchLimit
            } else {
                error
            }
        })?;
        if !result.status.is_success() {
            return Err(ChildOutputError::GitFailed);
        }
        Ok(result.stdout)
    }

    fn child_patch(
        &self,
        workspace: &Workspace,
        base: &GitRevision,
        operation: &Operation,
    ) -> Result<(Vec<u8>, BTreeSet<PathBuf>), ChildOutputError> {
        self.tracked_paths(workspace, base, operation)?;
        if !self
            .git_ok(&workspace.root, &["ls-files", "--others", "-z", "--"], operation)?
            .is_empty()
        {
            return Err(ChildOutputError::UnsupportedOutput);
        }
        let names = run(
            self.unfiltered_command(
                &workspace.root,
                &[
                    "diff",
                    "--name-only",
                    "-z",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    &base.0,
                    "--",
                ],
                operation,
            )?,
            operation,
            self.limits.process_output_bytes,
        )?;
        if !names.status.is_success() {
            return Err(ChildOutputError::GitFailed);
        }
        let mut paths = BTreeSet::new();
        let mut decoded = 0_u64;
        for name in names.stdout.split(|b| *b == 0).filter(|name| !name.is_empty()) {
            let path = relative_path(name)?;
            safe_relative(&workspace.root, &path)?;
            match fs::symlink_metadata(workspace.root.join(&path)) {
                Ok(metadata) => decoded = decoded.saturating_add(metadata.len()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(ChildOutputError::OperationFailed),
            }
            let object = format!("{}:{}", base.0, path.to_str().ok_or(ChildOutputError::UnsafePath)?);
            let result = run(
                self.git_command(&workspace.root, &["cat-file", "-s", &object])?,
                operation,
                self.limits.process_output_bytes,
            )?;
            if result.status.is_success() {
                decoded = decoded.saturating_add(
                    text_line(&result.stdout)?
                        .parse::<u64>()
                        .map_err(|_| ChildOutputError::GitFailed)?,
                );
            }
            if decoded > self.limits.patch_bytes as u64 {
                return Err(ChildOutputError::PatchLimit);
            }
            paths.insert(path);
        }
        let patch = self.diff(&workspace.root, base, operation)?;
        Ok((patch, paths))
    }

    fn preimage(
        &self,
        workspace: &Workspace,
        base: &GitRevision,
        paths: &BTreeSet<PathBuf>,
        operation: &Operation,
    ) -> Result<ContentHash, ChildOutputError> {
        if self.workspace(&workspace.root, operation)? != *workspace {
            return Err(ChildOutputError::UnsafePath);
        }
        if self.head(&workspace.root, operation)? != *base {
            return Err(ChildOutputError::StaleBase);
        }
        self.tracked_paths(workspace, base, operation)?;
        for path in paths {
            safe_relative(&workspace.root, path)?;
        }
        if !self.diff(&workspace.root, base, operation)?.is_empty()
            || !self
                .unfiltered_result(
                    &workspace.root,
                    &[
                        "diff",
                        "--cached",
                        "--binary",
                        "--full-index",
                        "--no-ext-diff",
                        "--no-textconv",
                        &base.0,
                        "--",
                    ],
                    operation,
                )?
                .is_empty()
        {
            return Err(ChildOutputError::Conflict);
        }
        let index = workspace.git_dir.join("index");
        safe_absolute(&index)?;
        let bytes = bounded_file(&index, self.limits.process_output_bytes)?;
        Ok(ContentHash::of(&bytes))
    }

    fn unfiltered_result(
        &self,
        root: &Path,
        args: &[&str],
        operation: &Operation,
    ) -> Result<Vec<u8>, ChildOutputError> {
        let result = run(
            self.unfiltered_command(root, args, operation)?,
            operation,
            self.limits.process_output_bytes,
        )?;
        if !result.status.is_success() {
            return Err(ChildOutputError::GitFailed);
        }
        Ok(result.stdout)
    }

    fn file_images(
        &self,
        root: &Path,
        paths: &BTreeSet<PathBuf>,
        operation: &Operation,
    ) -> Result<BTreeMap<PathBuf, Option<FileImage>>, ChildOutputError> {
        let mut images = BTreeMap::new();
        let mut remaining = self.limits.patch_bytes;
        for path in paths {
            operation.remaining()?;
            safe_relative(root, path)?;
            let full = root.join(path);
            let image = match fs::symlink_metadata(&full) {
                Ok(metadata) => {
                    let bytes = bounded_file(&full, remaining)?;
                    remaining -= bytes.len();
                    #[cfg(unix)]
                    let executable = { metadata.permissions().mode() & 0o111 != 0 };
                    #[cfg(not(unix))]
                    let executable = false;
                    Some(FileImage {
                        digest: ContentHash::of(&bytes),
                        executable,
                    })
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Err(ChildOutputError::OperationFailed),
            };
            images.insert(path.clone(), image);
        }
        Ok(images)
    }

    fn verify_application(
        &self,
        workspace: &Workspace,
        output: &OutputEvidence<'_>,
        authority: &IntegrationAuthority,
        operation: &Operation,
    ) -> Result<(), ChildOutputError> {
        if self.workspace(&workspace.root, operation)? != *workspace
            || &self.head(&workspace.root, operation)? != output.base
            || ContentHash::of(&bounded_file(
                &workspace.git_dir.join("index"),
                self.limits.process_output_bytes,
            )?) != authority.preimage
            || &self.file_images(&workspace.root, output.paths, operation)? != output.postimage
        {
            return Err(ChildOutputError::IndeterminateMutation);
        }
        operation.remaining()?;
        Ok(())
    }
}

fn text_line(bytes: &[u8]) -> Result<&str, ChildOutputError> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.strip_suffix('\n'))
        .filter(|text| !text.contains(['\n', '\r', '\0']))
        .ok_or(ChildOutputError::GitFailed)
}

fn validate_revision(revision: &str) -> Result<(), ChildOutputError> {
    if matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ChildOutputError::InvalidRevision)
    }
}

fn relative_path(raw: &[u8]) -> Result<PathBuf, ChildOutputError> {
    let text = std::str::from_utf8(raw).map_err(|_| ChildOutputError::UnsafePath)?;
    let path = Path::new(text);
    if text.is_empty()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")))
    {
        return Err(ChildOutputError::UnsafePath);
    }
    Ok(path.to_owned())
}

fn safe_absolute(path: &Path) -> Result<(), ChildOutputError> {
    if !path.is_absolute() {
        return Err(ChildOutputError::UnsafePath);
    }
    let mut current = PathBuf::new();
    for part in path.components() {
        if matches!(part, Component::ParentDir | Component::CurDir) {
            return Err(ChildOutputError::UnsafePath);
        }
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(ChildOutputError::UnsafePath);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ChildOutputError::UnsafePath),
        }
    }
    Ok(())
}

fn safe_relative(root: &Path, path: &Path) -> Result<(), ChildOutputError> {
    relative_path(path.to_str().ok_or(ChildOutputError::UnsafePath)?.as_bytes())?;
    safe_absolute(&root.join(path))?;
    match fs::symlink_metadata(root.join(path)) {
        Ok(metadata) if !metadata.is_file() => Err(ChildOutputError::UnsafePath),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ChildOutputError::UnsafePath),
    }
}

fn bounded_file(path: &Path, limit: usize) -> Result<Vec<u8>, ChildOutputError> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| ChildOutputError::OperationFailed)?
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| ChildOutputError::OperationFailed)?;
    if bytes.len() > limit {
        return Err(ChildOutputError::OutputLimit);
    }
    Ok(bytes)
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        signal_group(&self.0, Escalation::Told);
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
fn nonblocking(fd: &impl std::os::fd::AsFd) -> Result<(), ChildOutputError> {
    let flags = rustix::fs::fcntl_getfl(fd).map_err(|_| ChildOutputError::OperationFailed)?;
    rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK).map_err(|_| ChildOutputError::OperationFailed)
}

#[cfg(unix)]
fn run(mut command: Command, operation: &Operation, limit: usize) -> Result<ProcessOutput, ChildOutputError> {
    let remaining = operation.remaining()?;
    let started = Instant::now();
    let timeout = command.timeout.unwrap_or(remaining).min(remaining);
    let input = command.stdin.take().unwrap_or_default();
    let mut os = program(&command).map_err(|_| ChildOutputError::OperationFailed)?;
    os.stdin(if input.is_empty() {
        Stdio::null()
    } else {
        Stdio::piped()
    });
    os.stdout(Stdio::piped()).stderr(Stdio::piped());
    own_group(&mut os);
    let mut running = Running(os.spawn().map_err(|_| ChildOutputError::OperationFailed)?);
    let mut stdout = running.0.stdout.take().ok_or(ChildOutputError::OperationFailed)?;
    let mut stderr = running.0.stderr.take().ok_or(ChildOutputError::OperationFailed)?;
    nonblocking(&stdout)?;
    nonblocking(&stderr)?;
    let mut stdin = running.0.stdin.take();
    if let Some(pipe) = &stdin {
        nonblocking(pipe)?;
    }
    let mut written: usize = 0;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut out_ended = false;
    let mut err_ended = false;
    let mut exited = false;
    loop {
        operation.remaining()?;
        if started.elapsed() >= timeout {
            return Err(ChildOutputError::TimedOut);
        }
        if !exited && leader_exited(&running.0, false).map_err(|_| ChildOutputError::OperationFailed)? {
            signal_group(&running.0, Escalation::Told);
            exited = true;
        }
        drain(&mut stdout, &mut out, err.len(), limit, &mut out_ended)?;
        drain(&mut stderr, &mut err, out.len(), limit, &mut err_ended)?;
        if let Some(pipe) = stdin.as_mut() {
            match pipe.write(&input[written..input.len().min(written.saturating_add(4096))]) {
                Ok(count) => written += count,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
                    stdin = None;
                }
                Err(_) => return Err(ChildOutputError::OperationFailed),
            }
            if written == input.len() {
                stdin = None;
            }
        }
        if exited && out_ended && err_ended {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let status = running.0.wait().map_err(|_| ChildOutputError::OperationFailed)?;
    // The group was killed while its leader still pinned its identity. Do not
    // signal a reaped leader's numeric group again from the drop guard.
    std::mem::forget(running);
    Ok(ProcessOutput {
        status: ended(status),
        stdout: out,
        stderr: err,
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
    })
}

#[cfg(not(unix))]
fn run(_command: Command, _operation: &Operation, _limit: usize) -> Result<ProcessOutput, ChildOutputError> {
    Err(ChildOutputError::OperationFailed)
}

fn drain(
    source: &mut impl Read,
    output: &mut Vec<u8>,
    other: usize,
    limit: usize,
    ended: &mut bool,
) -> Result<(), ChildOutputError> {
    if *ended {
        return Ok(());
    }
    let mut bytes = [0_u8; 4096];
    match source.read(&mut bytes) {
        Ok(0) => *ended = true,
        Ok(count) => {
            if output.len().saturating_add(other).saturating_add(count) > limit {
                return Err(ChildOutputError::OutputLimit);
            }
            output.extend_from_slice(&bytes[..count]);
        }
        Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock || error.kind() == std::io::ErrorKind::Interrupted => {}
        Err(_) => return Err(ChildOutputError::OperationFailed),
    }
    Ok(())
}
