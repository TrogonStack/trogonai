//! The connection's workspace starts as the one `initialize` resolved.
//! `session/new`, `session/load` and `session/resume` may name a different
//! absolute directory; that session then uses it for file access, shell
//! commands, project instructions, project skills and its session record.
//! Connection settings such as model, provider, credentials and permission
//! policy stay as resolved at `initialize`.

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use thiserror::Error;

use trogonai_harness_agent::context_contract::GatheredContextSnapshot;
use trogonai_harness_agent::startup_skills::{LoadedSkills, load_skills};
use trogonai_harness_config::loader::SettingsLoader;
use trogonai_harness_config::{ConfigPaths, OpenMode, Store, StoreHost};
use trogonai_harness_host::trace_log;
use trogonai_harness_skills::{ROOT_POLICY, SkillHost, trace_diagnostics};
use trogonai_harness_workspace::access::{DirectoryIdentities, WorkspaceAccess};
use trogonai_harness_workspace::commands::CommittedDirectories;
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::server::{Connection, ServerState};

mod constants;
use constants::TRACE_SCOPE;

/// Why a client's `cwd` could not be staged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PrepareError {
    /// The request's params are not an object.
    #[error("Invalid params")]
    InvalidParams,
    /// `cwd` is present but not a string.
    #[error("cwd must be a string")]
    InvalidCwd,
    /// `cwd` is a relative path.
    #[error("cwd must be an absolute path")]
    CwdNotAbsolute,
    /// `cwd` does not name a directory that opens.
    #[error("cwd must name an existing directory")]
    CwdUnavailable,
    /// The settings that scope the new workspace could not be read.
    #[error("Workspace settings for cwd could not be loaded")]
    WorkspaceSettingsUnavailable,
}

/// A staged workspace for one session.
///
/// Nothing on the connection changes until [`Binding::commit`], so a request
/// rejected after staging leaves the active workspace untouched.
#[derive(Debug)]
pub struct Binding {
    root: WorkspaceRoot,
    access: WorkspaceAccess,
    skills: LoadedSkills,
}

impl Binding {
    /// The workspace this binding installs.
    #[must_use]
    pub fn root(&self) -> &WorkspaceRoot {
        &self.root
    }

    /// Installs the staged workspace on `connection` and clears the project
    /// context gathered for the previous one.
    ///
    /// The caller must already have released the previous session, because
    /// its settings were copied from the workspace this replaces.
    pub fn commit(self, connection: &mut Connection, tracer: &trogonai_harness_host::Tracer) {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "session workspace rebound bytes={}",
            self.root.as_path().as_os_str().len()
        );
        connection
            .skills
            .replace_loaded(Some(self.skills.dir), self.skills.skills, self.skills.diagnostics);
        connection.workspace_root = Some(self.root);
        connection.workspace_access = self.access;
        connection.context_snapshot = GatheredContextSnapshot::default();
    }
}

/// Stages the workspace named by `cwd` in `params`.
///
/// Answers `None` when `cwd` is absent or null, names the current workspace,
/// or this launch pins its workspace root.
///
/// # Errors
///
/// [`PrepareError`] when `cwd` is malformed, does not name a directory, or
/// the workspace's settings could not be read.
pub async fn prepare<Transport>(
    state: &ServerState<Transport>,
    params: Option<&Value>,
) -> Result<Option<Binding>, PrepareError> {
    if state.cfg.workspace_root_override.is_some() {
        return Ok(None);
    }
    let Some(params) = params else {
        return Ok(None);
    };
    let Some(object) = params.as_object() else {
        return Err(PrepareError::InvalidParams);
    };
    let cwd = match object.get("cwd") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(cwd)) => cwd,
        Some(_) => return Err(PrepareError::InvalidCwd),
    };
    if !Path::new(cwd).is_absolute() {
        return Err(PrepareError::CwdNotAbsolute);
    }

    let files = state.host.files.as_ref();
    let canonical = files
        .canonicalize(Path::new(cwd))
        .await
        .map_err(|_| PrepareError::CwdUnavailable)?;
    let root = WorkspaceRoot::new(canonical).map_err(|_| PrepareError::CwdUnavailable)?;
    if is_current_root(state, &root).await {
        return Ok(None);
    }
    let opens = files
        .metadata(root.as_path())
        .await
        .is_ok_and(|metadata| metadata.is_dir);
    if !opens {
        return Err(PrepareError::CwdUnavailable);
    }

    let access = load_access(state, &root).await?;
    let skills = load_skills(
        state.host.environment.as_ref(),
        SkillHost::new(files, state.host.platform.directories()),
        root.as_path(),
        &ROOT_POLICY,
        &state.cfg.skill_symlink_authorities().current(),
    )
    .await;
    trace_diagnostics(&state.host.tracer, "acp_session_workspace", &skills.diagnostics);

    Ok(Some(Binding { root, access, skills }))
}

async fn is_current_root<Transport>(state: &ServerState<Transport>, root: &WorkspaceRoot) -> bool {
    let current = state.connection.borrow().workspace_root.clone();
    let Some(current) = current else {
        return false;
    };
    if current == *root {
        return true;
    }
    state
        .host
        .files
        .canonicalize(current.as_path())
        .await
        .is_ok_and(|canonical| canonical == root.as_path())
}

/// Saved directories come from the profile entry for the new root; command
/// line directories and suppression apply to every session, exactly as
/// `initialize` scoped the workspace it resolved.
async fn load_access<Transport>(
    state: &ServerState<Transport>,
    root: &WorkspaceRoot,
) -> Result<WorkspaceAccess, PrepareError> {
    let host = &state.host;
    let paths = ConfigPaths::discover(host.environment.as_ref(), root.as_path())
        .map_err(|_| PrepareError::WorkspaceSettingsUnavailable)?;
    let profile = match &host.home {
        Some(home) => Some(
            Store::from_profile(
                home.store.handle().as_ref(),
                &home.profile(),
                OpenMode::ReadOnly,
                StoreHost::new(
                    Arc::clone(&host.clock),
                    Arc::clone(&host.timer),
                    Arc::clone(&host.entropy),
                ),
            )
            .await
            .map_err(|error| {
                trace_log!(
                    host.tracer,
                    TRACE_SCOPE,
                    "session workspace profile unavailable err={error}"
                );
                PrepareError::WorkspaceSettingsUnavailable
            })?,
        ),
        None => None,
    };
    let mut loader = SettingsLoader::new(&paths, Arc::clone(&host.files));
    if let Some(profile) = &profile {
        loader = loader.reading_profile(profile);
    }
    let detailed = loader.detailed(host.environment.as_ref()).await.map_err(|error| {
        trace_log!(
            host.tracer,
            TRACE_SCOPE,
            "session workspace settings unavailable err={error}"
        );
        PrepareError::WorkspaceSettingsUnavailable
    })?;
    let saved = match detailed.committed_directories() {
        CommittedDirectories::Unusable => Vec::new(),
        CommittedDirectories::Saved(saved) => saved.sources,
    };

    let identities = DirectoryIdentities::new(Arc::clone(&host.files));
    let unavailable = |error: trogonai_harness_workspace::access::AccessError| {
        trace_log!(
            host.tracer,
            TRACE_SCOPE,
            "session workspace access unavailable err={error}"
        );
        PrepareError::CwdUnavailable
    };
    WorkspaceAccess::load(&identities, root, &saved, &[], false)
        .await
        .map_err(unavailable)?
        .relaunched(
            &identities,
            root,
            &state.cfg.additional_directories,
            state.cfg.saved_directories_suppressed,
        )
        .await
        .map_err(unavailable)
}
