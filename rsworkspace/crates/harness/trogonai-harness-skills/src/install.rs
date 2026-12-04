//! Putting a skill on disk, and taking one off again.
//!
//! An install never writes into the place a skill will live until the whole
//! copy is already made. The contents are staged inside a transaction
//! directory, the destination is moved aside under a lock, the staged copy is
//! moved into place, and only then is anything thrown away. A commit that fails
//! puts the old skill back; a rollback that fails keeps the transaction
//! directory so a person still has both copies.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_host::private_state::{LeafName, LockError, PrivateFileLock, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Entropy, Timer};

use crate::commands::{
    Command, CommandRequest, CommandResult, InstallCommand, InstallResult, Notice, Provider, ProviderError,
};
use crate::contract::{
    MetadataPrefixError, SkillMetadataResult, parse_skill_file, read_metadata_prefix, resolve_metadata,
    validate_managed_skill_name,
};
use crate::install_source::{InstallSource, InstallSourceError};

mod constants;
pub use constants::{LOCK_DEADLINE, LOCK_DIR_NAME, SKILL_FILE, TRANSACTION_ATTEMPTS};
use constants::{ROOTS_NOTICE, USAGE_NOTICE, WORKSPACE_ROOTS_NOTICE};

/// The clone a fetch could not make.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the source could not be fetched: {0}")]
pub struct FetchFailedError(pub String);

/// The former name of [`FetchFailedError`].
pub type FetchFailed = FetchFailedError;

/// Whatever can put a remote repository's contents into a directory.
///
/// Ports the `git clone --depth 1` of `installFromGitHub` together with the draining of
/// everything it says while it works. All of that is one implementor's business, and none of it
/// is a decision this file makes, so it crosses as a single call.
#[async_trait]
pub trait SkillFetcher: Send + Sync {
    /// Puts everything at `url` into `destination`, which does not exist yet.
    ///
    /// # Errors
    ///
    /// Returns [`FetchFailedError`] when the source could not be reached, could not
    /// be read, or did not finish successfully.
    async fn clone_into(&self, url: &str, destination: &Path) -> Result<(), FetchFailedError>;
}

/// A fetcher for hosts that cannot reach a remote repository.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSkillFetcher;

#[async_trait]
impl SkillFetcher for NoSkillFetcher {
    async fn clone_into(&self, _url: &str, _destination: &Path) -> Result<(), FetchFailedError> {
        Err(FetchFailedError("this host cannot clone a repository".to_owned()))
    }
}

/// Why an install, a removal or a template did not happen.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The install source was not accepted.
    #[error(transparent)]
    Source(#[from] InstallSourceError),
    /// The name would not be safe as a directory under the managed root.
    #[error("{0} is not a name the managed root accepts")]
    InvalidName(String),
    /// Every transaction directory name that was tried was already taken.
    #[error("no free install transaction directory after {TRANSACTION_ATTEMPTS} attempts")]
    TransactionCollision,
    /// Another install is still working on this skill.
    #[error("another install holds {0}")]
    LockBusy(String),
    /// This host has no advisory locks, so an install cannot be made safe.
    #[error("this host cannot lock an install")]
    LockUnsupported,
    /// The commit failed and the old skill could not be put back.
    ///
    /// The transaction directory is deliberately left behind: it holds the only
    /// remaining copy of what was there before.
    #[error("{destination} was not restored; both copies are under {transaction}")]
    RollbackFailed {
        /// Where the skill was going.
        destination: PathBuf,
        /// The transaction directory that still holds the backup.
        transaction: PathBuf,
    },
    /// The source could not be fetched.
    #[error(transparent)]
    Fetch(#[from] FetchFailedError),
    /// The host refused a read or a write the install could not go on without.
    #[error(transparent)]
    File(#[from] FsError),
    /// The lock file itself could not be reached.
    #[error("the install lock could not be reached: {0}")]
    Lock(String),
}

/// Everything an install is allowed to reach.
///
/// Gathering the seams into one value is what lets an install be run against a filesystem in
/// memory, and it keeps the call signatures about the install rather than about where the clock
/// came from.
pub struct InstallHost<'host> {
    /// The filesystem everything is copied through.
    pub files: &'host dyn FileSystem,
    /// The private directory the per-skill install locks live under.
    ///
    /// Handing the store in says the same thing without this file having to ask a path for its
    /// parent.
    pub locks: &'host PrivateStore,
    /// Where a transaction directory's name comes from.
    pub entropy: &'host dyn Entropy,
    /// The clock the lock's deadline is measured on.
    pub clock: &'host dyn Clock,
    /// What the lock waits on between attempts.
    pub timer: &'host dyn Timer,
    /// Whether the person has asked for the install to stop.
    pub cancel: &'host CancelToken,
    /// Whatever can fetch a remote source.
    pub fetcher: &'host dyn SkillFetcher,
    /// Where a fetched source is put before it is looked at.
    ///
    /// Two installs started in the same millisecond share that directory, and each deletes it
    /// on the way out, so one of them deletes the other's clone.  has it:
    /// the name is drawn from entropy here, and where it is drawn under is the host's to say.
    pub scratch_root: &'host Path,
}

/// The three paths one install transaction works with.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TransactionPaths {
    root: PathBuf,
    staged: PathBuf,
    backup: PathBuf,
}

impl TransactionPaths {
    /// The paths a transaction named by `token` works with.
    #[must_use]
    pub fn new(skills_dir: &Path, token: [u8; 16]) -> Self {
        let suffix = trogonai_harness_types::hex::encode(&token);
        let root = skills_dir.join(format!(".skill-install-{suffix}"));
        Self {
            staged: root.join("staged"),
            backup: root.join("backup"),
            root,
        }
    }

    /// The transaction directory itself.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the new copy is built before anything is moved.
    #[must_use]
    pub fn staged(&self) -> &Path {
        &self.staged
    }

    /// Where whatever was already installed is moved to.
    #[must_use]
    pub fn backup(&self) -> &Path {
        &self.backup
    }
}

/// The managed install root, as something that can be written to.
pub struct ManagedSkills<'host> {
    host: InstallHost<'host>,
}

impl<'host> ManagedSkills<'host> {
    /// An installer reaching the disk through `host`.
    #[must_use]
    pub const fn new(host: InstallHost<'host>) -> Self {
        Self { host }
    }

    /// Installs everything `source` offers, or the one skill `filter` names.
    ///
    /// A source that names a directory on this machine is read where it is; anything else is
    /// fetched first. The order matters: a local path that happens to look like a repository is
    /// still a local path, and reading it costs nothing.
    ///
    /// # Errors
    ///
    /// See [`InstallError`].
    pub async fn install_from_source(
        &self,
        skills_dir: &Path,
        source: &str,
        filter: Option<&str>,
    ) -> Result<InstallResult, InstallError> {
        let request = InstallSource::parse(source, filter)?;
        if let Some(directory) = self.resolve_install_directory(request.source).await {
            let fallback = leaf_of(&directory);
            return self
                .install_from_directory(skills_dir, &directory, &fallback, request.filter)
                .await;
        }
        self.install_from_remote(skills_dir, &request).await
    }

    /// Takes a managed skill off the disk.
    ///
    /// Only a name the managed root would have accepted in the first place can be removed, so a
    /// name reaching out of the root is refused rather than followed.
    ///
    /// # Errors
    ///
    /// See [`InstallError`].
    pub async fn remove_skill(&self, skills_dir: &Path, name: &str) -> Result<(), InstallError> {
        self.check_name(name)?;
        remove_tree(self.host.files, &skills_dir.join(name)).await?;
        Ok(())
    }

    /// Writes an empty skill for a person to fill in, and says where.
    ///
    /// # Errors
    ///
    /// See [`InstallError`].
    pub async fn create_skill_template(&self, skills_dir: &Path, name: &str) -> Result<PathBuf, InstallError> {
        self.check_name(name)?;
        let skill_dir = skills_dir.join(name);
        self.host.files.create_dir_all(&skill_dir).await?;

        let path = skill_dir.join(SKILL_FILE);
        let template = format!(
            "---\nname: {name}\ndescription: Describe when this skill should activate\n---\n\n# {name}\n\nInstructions for this skill...\n"
        );
        self.host.files.write(&path, template.as_bytes()).await?;
        Ok(path)
    }

    /// Fetches `request` into a scratch directory and installs what it holds.
    ///
    /// The scratch directory is removed whether the install worked or not, because nothing
    /// above it ever refers to it again.
    async fn install_from_remote(
        &self,
        skills_dir: &Path,
        request: &InstallSource<'_>,
    ) -> Result<InstallResult, InstallError> {
        self.host.files.create_dir_all(skills_dir).await?;
        let scratch = self.host.scratch_root.join(self.scratch_name());

        let fetched = self.host.fetcher.clone_into(&request.clone_url(), &scratch).await;
        let installed = match fetched {
            Ok(()) => {
                self.install_from_directory(skills_dir, &scratch, request.repo_name(), request.filter)
                    .await
            }
            Err(failure) => Err(InstallError::Fetch(failure)),
        };

        let _ = remove_tree(self.host.files, &scratch).await;
        installed
    }

    /// Installs every skill directory under `source_dir` that is asked for.
    ///
    /// The source's own root is looked at first, so a repository that is one skill installs
    /// under the name the source was called rather than not at all, and then every `SKILL.md`
    /// below it is looked at in turn.
    ///
    /// A file that cannot be read is skipped rather than fatal.
    async fn install_from_directory(
        &self,
        skills_dir: &Path,
        source_dir: &Path,
        fallback_name: &str,
        filter: Option<&str>,
    ) -> Result<InstallResult, InstallError> {
        self.host.files.create_dir_all(skills_dir).await?;
        let mut result = InstallResult::empty();

        if let Some(content) = self.read_skill_file(&source_dir.join(SKILL_FILE)).await? {
            let parsed = parse_skill_file(&content);
            if let SkillMetadataResult::Valid(metadata) = resolve_metadata(parsed, fallback_name)
                && validate_managed_skill_name(fallback_name.as_bytes()).is_ok()
                && wanted(filter, metadata.name(), fallback_name)
            {
                self.copy_skill_dir(source_dir, skills_dir, fallback_name).await?;
                result.installed.push(metadata.name().to_owned());
            }
        }

        for skill_file in self.walk_skill_files(source_dir).await? {
            let Some(parent) = skill_file.parent() else {
                continue;
            };
            let dir_name = leaf_of(parent);
            if dir_name.starts_with('.') || validate_managed_skill_name(dir_name.as_bytes()).is_err() {
                continue;
            }
            let Some(content) = self.read_skill_file(&skill_file).await? else {
                continue;
            };
            let parsed = parse_skill_file(&content);
            let SkillMetadataResult::Valid(metadata) = resolve_metadata(parsed, &dir_name) else {
                continue;
            };
            if !wanted(filter, metadata.name(), &dir_name) {
                continue;
            }
            self.copy_skill_dir(parent, skills_dir, &dir_name).await?;
            result.installed.push(metadata.name().to_owned());
        }

        Ok(result)
    }

    /// Reads enough of a `SKILL.md` to know what it claims, if it can be read.
    ///
    /// `None` means the file is not there, is not a file, or said something no
    /// install can act on. An error means the host itself could not go on.
    async fn read_skill_file(&self, path: &Path) -> Result<Option<Vec<u8>>, InstallError> {
        let found = match self.host.files.metadata(path).await {
            Ok(found) => found,
            Err(error) if skippable(&error) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !found.is_file {
            return Ok(None);
        }
        match read_metadata_prefix(self.host.files, path, found.len).await {
            Ok(content) => Ok(Some(content)),
            Err(MetadataPrefixError::Read(error)) if !skippable(&error) => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    /// Every `SKILL.md` under `root`, in the order the directories are read.
    async fn walk_skill_files(&self, root: &Path) -> Result<Vec<PathBuf>, InstallError> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let entries = match self.host.files.read_dir(&directory).await {
                Ok(entries) => entries,
                Err(error) if skippable(&error) => continue,
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                let Ok(found_entry) = self.host.files.metadata(&entry).await else {
                    continue;
                };
                if found_entry.is_dir {
                    pending.push(entry);
                } else if found_entry.is_file && leaf_of(&entry) == SKILL_FILE && entry != root.join(SKILL_FILE) {
                    found.push(entry);
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// Copies one skill directory into the managed root, all of it or none.
    ///
    /// The staged copy is built first because a copy that fails halfway must not be what a
    /// person is left with, and the lock is taken only once there is something worth
    /// committing, so a long copy does not hold up another install that would not have
    /// collided.
    async fn copy_skill_dir(&self, source_dir: &Path, skills_dir: &Path, skill_name: &str) -> Result<(), InstallError> {
        self.check_name(skill_name)?;
        self.host.files.create_dir_all(skills_dir).await?;

        let destination = skills_dir.join(skill_name);
        let transaction = self.create_transaction(skills_dir).await?;
        let outcome = self
            .stage_and_commit(source_dir, &destination, skill_name, &transaction)
            .await;

        if !matches!(outcome, Err(InstallError::RollbackFailed { .. })) {
            let _ = remove_tree(self.host.files, transaction.root()).await;
        }
        outcome
    }

    /// Builds the copy, then swaps it in under the lock.
    async fn stage_and_commit(
        &self,
        source_dir: &Path,
        destination: &Path,
        skill_name: &str,
        transaction: &TransactionPaths,
    ) -> Result<(), InstallError> {
        copy_tree(self.host.files, source_dir, transaction.staged()).await?;
        let _lock = self.acquire_install_lock(skill_name).await?;

        let moved_existing = match self.host.files.rename(destination, transaction.backup()).await {
            Ok(()) => true,
            Err(FsError::NotFound(_)) => false,
            Err(error) => return Err(error.into()),
        };

        let Err(commit) = self.host.files.rename(transaction.staged(), destination).await else {
            return Ok(());
        };
        if !moved_existing {
            return Err(commit.into());
        }
        match self.host.files.rename(transaction.backup(), destination).await {
            Ok(()) => Err(commit.into()),
            Err(_) => Err(InstallError::RollbackFailed {
                destination: destination.to_path_buf(),
                transaction: transaction.root().to_path_buf(),
            }),
        }
    }

    /// Makes a transaction directory nothing else is using.
    ///
    /// The name is drawn again on a collision rather than reused, because the directory already
    /// being there is the only evidence another install is using it.
    async fn create_transaction(&self, skills_dir: &Path) -> Result<TransactionPaths, InstallError> {
        for _ in 0..TRANSACTION_ATTEMPTS {
            let mut token = [0_u8; 16];
            self.host.entropy.fill(&mut token);
            let transaction = TransactionPaths::new(skills_dir, token);
            match self.host.files.metadata(transaction.root()).await {
                Ok(_) => continue,
                Err(FsError::NotFound(_)) => {}
                Err(error) => return Err(error.into()),
            }
            self.host.files.create_dir_all(transaction.root()).await?;
            return Ok(transaction);
        }
        Err(InstallError::TransactionCollision)
    }

    /// Waits for this skill to be nobody else's to write.
    ///
    /// A host with no advisory locks refuses rather than carrying on unlocked: the caller asked
    /// to be alone with the directory, and nothing here can promise that.
    async fn acquire_install_lock(&self, skill_name: &str) -> Result<PrivateFileLock, InstallError> {
        let directory =
            LeafName::new(LOCK_DIR_NAME).map_err(|unsafe_name| InstallError::Lock(unsafe_name.to_string()))?;
        let name = LeafName::new(skill_name).map_err(|_| InstallError::InvalidName(skill_name.to_owned()))?;
        let locks = self
            .host
            .locks
            .child(&directory)
            .await
            .map_err(|error| InstallError::Lock(error.to_string()))?;
        locks
            .lock(&name, LOCK_DEADLINE, self.host.clock, self.host.timer, self.host.cancel)
            .await
            .map_err(|error| match error {
                LockError::Busy | LockError::Cancelled => InstallError::LockBusy(skill_name.to_owned()),
                LockError::Unsupported => InstallError::LockUnsupported,
                LockError::Unavailable(failure) => InstallError::Lock(failure.to_string()),
            })
    }

    /// The directory `source` names on this machine, when it names one.
    ///
    /// Anything that is not a directory here is something to be fetched, which is why not
    /// finding one is an answer rather than a failure.
    async fn resolve_install_directory(&self, source: &str) -> Option<PathBuf> {
        let path = Path::new(source);
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.host.files.canonicalize(path).await.ok()?
        };
        self.host
            .files
            .metadata(&resolved)
            .await
            .ok()
            .filter(|found| found.is_dir)
            .map(|_| resolved)
    }

    /// A scratch directory name nothing else is going to pick.
    fn scratch_name(&self) -> String {
        let mut token = [0_u8; 8];
        self.host.entropy.fill(&mut token);
        let mut name = String::from("trogonai-skill-install-");
        name.push_str(&trogonai_harness_types::hex::encode(&token));
        name
    }

    /// Refuses a name the managed root would not accept as a directory.
    fn check_name(&self, name: &str) -> Result<(), InstallError> {
        validate_managed_skill_name(name.as_bytes()).map_err(|_| InstallError::InvalidName(name.to_owned()))
    }
}

#[async_trait]
impl Provider for ManagedSkills<'_> {
    fn parse<'input>(&self, rest: &'input str) -> Command<'input> {
        Command::parse(rest)
    }

    async fn execute(&self, command: Command<'_>, request: CommandRequest<'_>) -> Result<CommandResult, ProviderError> {
        match command {
            Command::List => Ok(CommandResult::OpenMenu),
            Command::Show(name) => Ok(match request.find(name) {
                Some(found) => CommandResult::FocusMenu(found.name().to_string()),
                None => not_found(name),
            }),
            Command::Install(install) => Ok(self.install_result(request.skills_dir, install).await),
            Command::Create(name) => self.create_result(request.skills_dir, name).await,
            Command::Remove(name) => Ok(self.remove_result(request, name).await),
            Command::Path => Ok(CommandResult::Notice(Notice::reporting(format!(
                "{WORKSPACE_ROOTS_NOTICE}\ntrogonai-agent managed install root: {}\n{ROOTS_NOTICE}",
                request.skills_dir.display()
            )))),
            Command::Usage => Ok(CommandResult::Notice(Notice::reporting(USAGE_NOTICE))),
        }
    }
}

impl ManagedSkills<'_> {
    /// Answers `/skills add`, saying so when the source held nothing wanted.
    ///
    /// Every way an install can fail reads the same to the person, because
    /// every one of them is answered the same way: look again at what was
    /// typed. The one distinction worth drawing is between a source that could
    /// not be used and a source that simply did not hold the skill asked for.
    async fn install_result(&self, skills_dir: &Path, install: InstallCommand<'_>) -> CommandResult {
        let Ok(result) = self
            .install_from_source(skills_dir, install.source, install.filter)
            .await
        else {
            return CommandResult::Notice(Notice::reporting(
                "Failed to install. Check the source path or URL and try again.",
            ));
        };
        if !result.is_empty() {
            return CommandResult::Installed(result);
        }
        CommandResult::Notice(Notice::reporting(match install.filter {
            Some(filter) => format!("Skill '{filter}' not found in the repository."),
            None => "No skills found (no SKILL.md files).".to_owned(),
        }))
    }

    /// Answers `/skills create`, or says the name cannot be one.
    async fn create_result(&self, skills_dir: &Path, name: &str) -> Result<CommandResult, ProviderError> {
        match self.create_skill_template(skills_dir, name).await {
            Ok(path) => Ok(CommandResult::Notice(Notice::changing(format!(
                "Created {}",
                path.display()
            )))),
            Err(InstallError::InvalidName(_)) => Ok(CommandResult::Notice(Notice::reporting(
                "Invalid skill name. Use a single directory name without '/' or '\\'.",
            ))),
            Err(failure) => Err(ProviderError::new(failure.to_string())),
        }
    }

    /// Answers `/skills remove`, refusing anything this side did not install.
    ///
    /// A skill found under somebody else's root is not this command's to take
    /// away, so the answer names the root it came from and where to go instead.
    async fn remove_result(&self, request: CommandRequest<'_>, name: &str) -> CommandResult {
        let Some(skill) = request.find(name) else {
            return not_found(name);
        };
        if !skill.is_managed_install() {
            return CommandResult::Notice(Notice::reporting(format!(
                "Skill '{name}' comes from {}, not the trogonai managed install root. Remove it from {}.",
                skill.source().label(),
                skill.path().display()
            )));
        }
        let directory = leaf_of(skill.path());
        if self.remove_skill(request.skills_dir, &directory).await.is_err() {
            return CommandResult::Notice(Notice::reporting(format!("Failed to remove skill '{name}'.")));
        }
        CommandResult::Notice(Notice::changing(format!("Removed skill '{name}'.")))
    }
}

/// The one answer both `show` and `remove` give a name nothing holds.
fn not_found(name: &str) -> CommandResult {
    CommandResult::Notice(Notice::reporting(format!("Skill '{name}' not found.")))
}

/// Whether this skill is one the person asked for.
fn wanted(filter: Option<&str>, declared: &str, directory: &str) -> bool {
    filter.is_none_or(|requested| requested == declared || requested == directory)
}

/// Whether a file that could not be read should be stepped over.
///
/// Ports the two `propagateInstall*Error` switches. A missing file, a name held
/// by the wrong kind of thing, and a refused read are all reasons to look at
/// the next candidate. Anything the host could not name is the machine being
/// out of something, and going on would install a repository minus whichever
/// skills happened to be read while it was.
fn skippable(error: &FsError) -> bool {
    !matches!(error, FsError::Other { .. })
}

/// The last component of a path, as text.
fn leaf_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Copies a directory into a new one, leaving out anything version control's.
async fn copy_tree(files: &dyn FileSystem, source_dir: &Path, destination: &Path) -> Result<(), FsError> {
    files.create_dir_all(destination).await?;
    let mut pending = vec![(source_dir.to_path_buf(), destination.to_path_buf())];
    while let Some((from, to)) = pending.pop() {
        files.create_dir_all(&to).await?;
        for entry in files.read_dir(&from).await? {
            let name = leaf_of(&entry);
            if name.starts_with(".git") {
                continue;
            }
            let target = to.join(&name);
            let found = files.metadata(&entry).await?;
            if found.is_dir {
                pending.push((entry, target));
            } else if found.is_file {
                let contents = files.read(&entry).await?;
                files.write(&target, &contents).await?;
            }
        }
    }
    Ok(())
}

/// Removes a path and everything under it, if it is there at all.
///
/// Directories are emptied before they are removed, deepest first, because the host's own
/// remove refuses one that still holds names. A directory that is already gone by the time its
/// turn comes is what was wanted, not a failure: it is how a host that keeps no entry for an
/// empty directory answers, and it is also what a second remover racing this one leaves behind.
async fn remove_tree(files: &dyn FileSystem, path: &Path) -> Result<(), FsError> {
    let found = match files.metadata(path).await {
        Ok(found) => found,
        Err(FsError::NotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    if !found.is_dir {
        return files.remove(path).await;
    }

    let mut directories = Vec::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        directories.push(directory.clone());
        for entry in files.read_dir(&directory).await? {
            match files.metadata(&entry).await {
                Ok(found) if found.is_dir => pending.push(entry),
                Ok(_) => files.remove(&entry).await?,
                Err(FsError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    for directory in directories.into_iter().rev() {
        match files.remove_dir(&directory).await {
            Ok(()) | Err(FsError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
