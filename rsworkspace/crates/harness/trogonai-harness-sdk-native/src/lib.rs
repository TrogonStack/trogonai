#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Native capability descriptors for the direct Rust SDK.

mod constants;
/// Explicit native loading of `contract-checker` WebAssembly components.
pub mod contract;
mod directories;
mod file_tools;
mod files;
/// Explicit native loading of `status-hook` WebAssembly components.
pub mod hooks;
mod journal;
/// Explicit native loading of `model-call-plugin` WebAssembly components.
pub mod model_call;
/// Explicit, bounded host-directory loading into SDK skill catalogs.
pub mod skills;

pub use contract::{ContractCheckerComponentError, LocalContractChecker};
pub use hooks::{HookComponentError, LocalHooks};
pub use journal::{JournalLimits, LocalJournal};
pub use model_call::{LocalModelCall, ModelCallComponentError};
pub use skills::{
    LoadedSkillDirectory, LocalSkills, SkillDirectoryDiagnostic, SkillDirectoryDiagnosticCause, SkillDirectoryError,
};

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_sdk::{
    CanonicalSessions, Error, HostCapabilities, HostProfile, LocalHostFactory, SessionReopenError,
};

struct NativeFactory {
    workspace: PathBuf,
    sessions_root: Option<PathBuf>,
}

impl LocalHostFactory for NativeFactory {
    fn register_file_writes(
        &self,
        tools: &mut trogonai_harness_tooling::Registry,
        workspace: &Path,
        clock: Arc<dyn trogonai_harness_host::Clock>,
        tracer: Arc<trogonai_harness_host::Tracer>,
    ) -> Result<(), Error> {
        file_tools::register_writes(tools, workspace, clock, tracer)
    }

    fn register_file_tools(
        &self,
        tools: &mut trogonai_harness_tooling::Registry,
        workspace: &Path,
        directories: Option<Arc<dyn trogonai_harness_host::DirectoryTree>>,
        files: Arc<dyn trogonai_harness_host::FileSystem>,
        clock: Arc<dyn trogonai_harness_host::Clock>,
        tracer: Arc<trogonai_harness_host::Tracer>,
    ) -> Result<(), Error> {
        register_file_tools(tools, workspace, directories, files, clock, tracer)
    }

    fn canonical_sessions(&self) -> Result<Option<CanonicalSessions>, Error> {
        let Some(root) = &self.sessions_root else {
            return Ok(None);
        };
        let directory = trogonai_harness_host_native::private_state::open_private_dir(root)
            .map_err(|_| SessionReopenError::Unavailable)?;
        CanonicalSessions::admitted(directory, root.clone()).map(Some)
    }

    fn open(&self) -> Result<HostCapabilities, Error> {
        let root = std::fs::canonicalize(&self.workspace).map_err(|error| Error::Runtime(error.to_string()))?;
        if !root.is_dir() {
            return Err(Error::InvalidInput("workspace must be a directory"));
        }
        let clock = Arc::new(trogonai_harness_host_native::SystemClock::new());
        let directories = Arc::new(
            directories::ReadOnlyDirectories::open(root.clone()).map_err(|error| Error::Runtime(error.to_string()))?,
        );
        let files = Arc::new(files::ReadOnlyFiles::new(root.clone()));
        let platform = trogonai_harness_sdk::Host::builder(
            trogonai_harness_host::Capabilities::SANDBOXED,
            clock,
            files,
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
            Arc::new(trogonai_harness_host::NoSecretStore),
            Arc::new(trogonai_harness_host::NoUrlOpener),
        )
        .with_directories(directories)
        .with_working_directory(root)
        .build();
        Ok(HostCapabilities {
            platform,
            timer: Arc::new(trogonai_harness_host_native::BlockingTimer),
            entropy: Arc::new(
                trogonai_harness_host_native::SystemEntropy::open()
                    .map_err(|error| Error::Runtime(error.to_string()))?,
            ),
            environment: Arc::new(trogonai_harness_host::NoEnvironment),
        })
    }
}

/// Registers the file tools a native host serves into `tools`: `read_file`,
/// `list_files`, `grep_files` and `glob_files`, from the components this crate
/// carries, admitted to `workspace` alone.
///
/// A host factory of its own calls this from
/// [`LocalHostFactory::register_file_tools`] to serve the same tools. With
/// `directories`, its own directory tree, every read, search and change goes
/// through that tree and `files`, the same files by path, rather than this
/// machine's filesystem.
///
/// # Errors
///
/// Returns why the components could not be served, including a build that
/// carries none.
pub fn register_file_tools(
    tools: &mut trogonai_harness_tooling::Registry,
    workspace: &Path,
    directories: Option<Arc<dyn trogonai_harness_host::DirectoryTree>>,
    files: Arc<dyn trogonai_harness_host::FileSystem>,
    clock: Arc<dyn trogonai_harness_host::Clock>,
    tracer: Arc<trogonai_harness_host::Tracer>,
) -> Result<(), Error> {
    file_tools::register(tools, workspace, directories, files, clock, tracer)
}

/// A descriptor that has not opened a directory, entropy source or executor.
pub struct LocalHost {
    workspace: PathBuf,
    sessions_root: Option<PathBuf>,
    skills: Option<trogonai_harness_sdk::skills::SkillCatalog>,
    lifecycle_hooks: Option<trogonai_harness_sdk::hooks::HookRuntimeView>,
    model_call_hook: Option<Arc<dyn trogonai_harness_sdk::model_call::ModelCallHook>>,
    contract_checker: Option<trogonai_harness_sdk::contract::ContractCheckerOpener>,
    task_contract: Option<trogonai_harness_sdk::contract::TaskContract>,
    context_provider: Option<Arc<dyn trogonai_harness_sdk::context::ContextProvider>>,
    search_provider: Option<Arc<dyn trogonai_harness_sdk::search::SearchProvider>>,
}

impl LocalHost {
    /// Admits native canonical session storage separately from read-only tool files.
    ///
    /// `sessions_root` names the explicit sessions directory, without inferring a home.
    pub fn durable_read_only(workspace: impl AsRef<Path>, sessions_root: impl AsRef<Path>) -> Result<Self, Error> {
        let mut descriptor = Self::read_only(workspace)?;
        let root = sessions_root.as_ref();
        if !root.is_absolute() {
            return Err(Error::InvalidInput("sessions root must be absolute"));
        }
        descriptor.sessions_root = Some(root.to_path_buf());
        Ok(descriptor)
    }

    /// Selects a read-only local workspace with volatile canonical session state.
    pub fn read_only(workspace: impl AsRef<Path>) -> Result<Self, Error> {
        let workspace = workspace.as_ref().to_path_buf();
        if !workspace.is_absolute() {
            return Err(Error::InvalidInput("workspace must be absolute"));
        }
        Ok(Self {
            workspace,
            sessions_root: None,
            skills: None,
            lifecycle_hooks: None,
            model_call_hook: None,
            contract_checker: None,
            task_contract: None,
            context_provider: None,
            search_provider: None,
        })
    }

    /// Explicitly attaches a bounded host-supplied skill catalog to this profile.
    ///
    /// Profiles expose no skills by default. Attaching a catalog grants no
    /// additional filesystem, home, workspace, credential, or plugin authority.
    #[must_use]
    pub fn with_skills(mut self, skills: trogonai_harness_sdk::skills::SkillCatalog) -> Self {
        self.skills = Some(skills);
        self
    }

    /// Explicitly attaches frozen lifecycle hooks to this profile.
    #[must_use]
    pub fn with_lifecycle_hooks(mut self, hooks: trogonai_harness_sdk::hooks::HookRuntimeView) -> Self {
        self.lifecycle_hooks = Some(hooks);
        self
    }

    /// Explicitly attaches a per-model-call policy hook to this profile.
    #[must_use]
    pub fn with_model_call_hook(mut self, hook: Arc<dyn trogonai_harness_sdk::model_call::ModelCallHook>) -> Self {
        self.model_call_hook = Some(hook);
        self
    }

    /// Explicitly attaches a bounded [`trogonai_harness_sdk::model_call::ModelCallPlugin`]
    /// to this profile.
    #[must_use]
    pub fn with_model_call_plugin(mut self, plugin: trogonai_harness_sdk::model_call::ModelCallPlugin) -> Self {
        self.model_call_hook = Some(plugin.hook(None));
        self
    }

    /// Explicitly attaches a fixed task-contract checker to this profile.
    #[must_use]
    pub fn with_contract_checker(mut self, checker: Arc<dyn trogonai_harness_sdk::contract::ContractChecker>) -> Self {
        self.contract_checker = Some(trogonai_harness_sdk::contract::fixed_contract_checker(checker));
        self
    }

    /// Explicitly attaches a workspace-scoped task-contract checker opener to this profile.
    #[must_use]
    pub fn with_contract_checker_opener(
        mut self,
        opener: trogonai_harness_sdk::contract::ContractCheckerOpener,
    ) -> Self {
        self.contract_checker = Some(opener);
        self
    }

    /// Explicitly holds sessions opened under this profile to `contract`.
    #[must_use]
    pub fn with_task_contract(mut self, contract: trogonai_harness_sdk::contract::TaskContract) -> Self {
        self.task_contract = Some(contract);
        self
    }

    /// Explicitly attaches a typed host-supplied project context provider.
    #[must_use]
    pub fn with_context_provider(mut self, provider: Arc<dyn trogonai_harness_sdk::context::ContextProvider>) -> Self {
        self.context_provider = Some(provider);
        self
    }

    /// Explicitly attaches a host-supplied web search provider and admits `web_search`.
    #[must_use]
    pub fn with_search_provider(mut self, provider: Arc<dyn trogonai_harness_sdk::search::SearchProvider>) -> Self {
        self.search_provider = Some(provider);
        self
    }

    /// Describes the profile without opening native capabilities or running work.
    pub fn profile(self) -> Result<HostProfile, Error> {
        let canonical = self.sessions_root.is_some();
        let workspace = self.workspace.clone();
        let Self {
            workspace: factory_workspace,
            sessions_root,
            skills,
            lifecycle_hooks,
            model_call_hook,
            contract_checker,
            task_contract,
            context_provider,
            search_provider,
        } = self;
        let factory = Rc::new(NativeFactory {
            workspace: factory_workspace,
            sessions_root,
        });
        let mut profile = if canonical {
            HostProfile::canonical_read_only(workspace, factory)?
        } else {
            HostProfile::volatile_read_only(workspace, factory)?
        };
        if let Some(catalog) = skills {
            profile = profile.with_skills(catalog)?;
        }
        if let Some(hooks) = lifecycle_hooks {
            profile = profile.with_lifecycle_hooks(hooks)?;
        }
        if let Some(hook) = model_call_hook {
            profile = profile.with_model_call_hook(hook)?;
        }
        if let Some(opener) = contract_checker {
            profile = profile.with_contract_checker_opener(opener)?;
        }
        if let Some(contract) = task_contract {
            profile = profile.with_task_contract(contract)?;
        }
        if let Some(provider) = context_provider {
            profile = profile.with_context_provider(provider)?;
        }
        if let Some(provider) = search_provider {
            profile = profile.with_search_provider(provider)?;
        }
        Ok(profile)
    }
}
