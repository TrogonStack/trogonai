//! `TROGONAI_AGENT_TOOL_COMPONENTS`: where the file tools' components come from.
//!
//! Every file tool (`read_file`, `list_files`, `grep_files`, `glob_files`,
//! `write_file`, `edit_file`, `create_folder`, `delete_file`, `rename_file` and
//! `copy_file`) is served by a tool component, registered under that name.
//!
//! - Unset, the binary serves the copies it carries (see `build.rs`: a release
//!   always carries them, and any build does once `mise run harness:components` has
//!   run). A binary that carries none has no file tools, and says so.
//! - Set to a directory, the components in it are served instead.
//!
//! There are no native file tools, and `native` is no longer a selection: it
//! is refused with that reason. A directory missing a component fails the
//! launch, and components that cannot be compiled leave no file tool at all,
//! with the reason printed.
//!
//! The components are compiled once per process, beside the rest of the launch,
//! and the first registry to need them waits for them. A release carries the
//! built-in copies' code precompiled for its target, and loads it without
//! compiling. Otherwise, or on a host that cannot run that code, their
//! compiled code is kept in the profile's `cache/tool-components`, so they are
//! compiled on the first launch only. Each registry admits them to
//! its own workspace root, and a component sees nothing outside that root.
//! A write or edit is staged and previewed before permission is asked, and the
//! component then runs once, held to the exact change that was approved. A
//! new folder has no content to preview, so `create_folder` is approved as a
//! path, and the component may create only that
//! directory and its missing parents. `delete_file` is approved as a path the
//! same way, and the component may remove only that entry, as it was when it
//! looked. `rename_file` and `copy_file` name two paths, so each call is
//! approved as a whole, and the component may move
//! or copy only from the approved source to the approved destination.
//! The tools that run commands or reach the network stay native here.

/// Embeds each component `<stem>.wasm` from the directory `build.rs` was given.
#[cfg(trogonai_embedded_tool_components)]
macro_rules! embedded {
    ($($stem:literal),* $(,)?) => {
        &[$(embedded_component!(
            concat!($stem, ".wasm"),
            include_bytes!(concat!(env!("TROGONAI_EMBEDDED_TOOL_COMPONENTS"), "/", $stem, ".wasm")),
            $stem
        )),*]
    };
}

mod constants;

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};

use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{Clock, Tracer};
use trogonai_harness_tool_roles::tool_adapter::{
    compile_embedded_tool_components, compile_tool_components, component_tools,
};
use trogonai_harness_tool_roles::{CompiledToolRoles, EmbeddedComponent, NativeToolRoles, ToolComponentPath};
use trogonai_harness_tooling::Registry;

use crate::constants::TOOL_COMPONENTS;
use constants::{COMPILING, EMBEDDED, MISSING, NATIVE, SELECTED, VARIABLE};

/// Components as a binary carries them: each file name, its bytes and, in a
/// release, its precompiled code.
type Embedded = [EmbeddedComponent<'static>];

/// Compiled components, `None` when none are served (an isolated backend).
type Compiled = Result<Option<Arc<CompiledToolRoles>>, String>;

/// What a launch does about the file tools.
enum Choice {
    /// Load nothing: the isolated backend serves no file tools at all.
    Nothing,
    /// Serve none, and say why: the binary carries no components.
    Missing,
    /// Compile these components and serve them.
    Compile(Source),
}

/// Where the selected components come from.
enum Source {
    /// The files of a named directory, each checked to be there.
    Directory(Vec<ToolComponentPath>),
    /// The copies this binary carries, with the profile their compiled code
    /// is kept in, when there is one.
    Embedded(&'static Embedded, Option<PathBuf>),
}

/// Chooses the components `environment` selects, if it selects any, and starts
/// compiling them.
///
/// Nothing is loaded under the isolated execution backend, whose commands and
/// files live in a container these components could not see. Compiling takes
/// a noticeable moment, so it runs beside the rest of the launch, and a command
/// that never builds a tool registry never waits for it.
///
/// # Errors
///
/// Returns the message to print when the variable names a directory that does
/// not hold the components.
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let source = match choose(environment, EMBEDDED)? {
        Choice::Nothing => {
            let _ = SELECTED.set(Ok(None));
            return Ok(());
        }
        Choice::Missing => {
            // Not a launch failure: a command that never asks for a file tool
            // still runs. A session that does is told why it has none.
            let _ = SELECTED.set(Err(MISSING.to_owned()));
            return Ok(());
        }
        Choice::Compile(source) => source,
    };
    let compiling = std::thread::Builder::new()
        .name("tool-components".to_owned())
        .spawn(move || compile(&source).map(Some))
        .map_err(|error| format!("{VARIABLE}: could not start compiling: {error}"))?;
    *COMPILING.lock().unwrap_or_else(PoisonError::into_inner) = Some(compiling);
    Ok(())
}

/// The selected components, waiting for them to finish compiling.
fn selected() -> Result<Option<&'static Arc<CompiledToolRoles>>, String> {
    SELECTED
        .get_or_init(|| {
            let compiling = COMPILING.lock().unwrap_or_else(PoisonError::into_inner).take();
            compiling.map_or(Ok(None), |compiling| {
                compiling
                    .join()
                    .unwrap_or_else(|_| Err(format!("{VARIABLE}: compiling the tool components panicked")))
            })
        })
        .as_ref()
        .map(Option::as_ref)
        .map_err(Clone::clone)
}

/// The components `environment` selects, compiled now.
#[cfg(test)]
fn load_selected(environment: &dyn Environment, embedded: Option<&'static Embedded>) -> Compiled {
    match choose(environment, embedded)? {
        Choice::Nothing => Ok(None),
        Choice::Missing => Err(MISSING.to_owned()),
        Choice::Compile(source) => compile(&source).map(Some),
    }
}

/// Where the components `environment` selects come from, given what this
/// binary carries; `None` serves none of them.
fn choose(environment: &dyn Environment, embedded: Option<&'static Embedded>) -> Result<Choice, String> {
    let selected = environment
        .var(VARIABLE)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if selected
        .as_deref()
        .is_some_and(|value| value.eq_ignore_ascii_case(NATIVE))
    {
        return Err(format!(
            "{VARIABLE}: `native` is no longer a selection; the native file tools were \
             removed. Unset it to use the built-in components, or name a directory of them \
             (`./native` for a directory of that name)."
        ));
    }
    if crate::execution_backend::is_docker(environment) {
        return Ok(Choice::Nothing);
    }
    Ok(match (selected, embedded) {
        (Some(directory), _) => Choice::Compile(Source::Directory(paths(Path::new(&directory))?)),
        (None, Some(components)) => Choice::Compile(Source::Embedded(components, cache(environment))),
        (None, None) => Choice::Missing,
    })
}

/// The profile whose `cache/tool-components` keeps the built-in components'
/// compiled code, so compiling them is paid once per release rather than at
/// every launch. `None` (no usable profile) compiles them every time.
fn cache(environment: &dyn Environment) -> Option<PathBuf> {
    trogonai_harness_host::selected_profile(environment)
        .ok()
        .flatten()
        .map(|profile| profile.root().to_path_buf())
        .filter(|root| root.is_absolute())
}

/// The profile's compiled-code directory, made ready to hold it, or `None`
/// to compile without keeping it.
///
/// Left to itself, wasmtime creates its cache directory and every missing
/// parent with the default mode, at every launch. A read-only command would
/// then create an absent profile, a profile the launch goes on to refuse
/// would be created anyway, through a link if it is reached through one,
/// and a new profile's parents would be open to other users. So the cache is
/// kept only in a profile that already exists and is reached without
/// following a link, and its own levels are made private the way all other
/// private state is.
#[cfg(unix)]
fn prepared_cache(profile: &Path) -> Option<PathBuf> {
    let store = trogonai_harness_host::PrivateStore::new(trogonai_harness_host_native::open_private_dir(profile).ok()?);
    futures_executor::block_on(async {
        let mut level = store;
        for name in [
            const { trogonai_harness_host::LeafName::from_static("cache") },
            const { trogonai_harness_host::LeafName::from_static("tool-components") },
        ] {
            level = level.child(&name).await.ok()?;
        }
        Some(())
    })?;
    Some(profile.join("cache").join("tool-components"))
}

/// Without a way to walk the profile refusing links, nothing is kept.
#[cfg(not(unix))]
fn prepared_cache(_profile: &Path) -> Option<PathBuf> {
    None
}

/// Every component's path in `directory`, refusing one that is missing.
fn paths(directory: &Path) -> Result<Vec<ToolComponentPath>, String> {
    TOOL_COMPONENTS
        .iter()
        .map(|name| {
            let path: PathBuf = directory.join(name);
            if !path.is_file() {
                return Err(format!(
                    "{VARIABLE}: {} is missing {name}; run `mise run harness:components`",
                    directory.display()
                ));
            }
            ToolComponentPath::new(path).map_err(|error| format!("{VARIABLE}: {error}"))
        })
        .collect()
}

fn compile(source: &Source) -> Result<Arc<CompiledToolRoles>, String> {
    match source {
        Source::Directory(paths) => compile_tool_components(paths).map_err(|error| format!("{VARIABLE}: {error:#}")),
        Source::Embedded(components, cache) => {
            let cache = cache.as_deref().and_then(prepared_cache);
            compile_embedded_tool_components(components, cache.as_deref())
                .map_err(|error| format!("the built-in tool components: {error:#}"))
        }
    }
}

/// Adds the selected components to `registry` as the file tools, admitted to
/// `workspace`.
///
/// Does nothing when no components were selected. Each call a component
/// answers is recorded in `tracer`, so a trace says which calls a component
/// served rather than leaving that to be inferred from what it said.
///
/// # Errors
///
/// Returns the message to print when the selected components cannot serve this
/// workspace. The session then has no file tools: there is nothing native to
/// fall back to.
pub fn register(
    registry: &mut Registry,
    workspace: &Path,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<(), String> {
    register_with(selected()?, registry, workspace, clock, tracer)
}

fn register_with(
    compiled: Option<&Arc<CompiledToolRoles>>,
    registry: &mut Registry,
    workspace: &Path,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<(), String> {
    let Some(compiled) = compiled else {
        return Ok(());
    };
    let roles = NativeToolRoles::from_compiled_admitted(Arc::clone(compiled), Some(workspace), None, None, None, None)
        .map_err(|error| format!("{VARIABLE}: {error:#}"))?;
    let tools = component_tools(roles, clock, tracer).map_err(|error| format!("{VARIABLE}: {error}"))?;
    tools
        .register_into(registry)
        .map_err(|error| format!("{VARIABLE}: {error}"))
}

/// Serves the selected components again at another workspace root, for a
/// child agent isolated in a worktree of its own.
///
/// The components are admitted to one root when they are registered, so the
/// launch's copies would read and change the parent's checkout; these are
/// admitted to the child's root alone.
pub struct ComponentWorkspaceTools {
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
    /// The components already built for each root. Building one starts an
    /// executor, and a child's worktree root is fixed for its life, so each
    /// of its turns reuses what its first turn built.
    built: std::cell::RefCell<std::collections::HashMap<PathBuf, Registry>>,
}

impl ComponentWorkspaceTools {
    /// Rebinding that records each served call in `tracer`, timed by `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, tracer: Arc<Tracer>) -> Self {
        Self {
            clock,
            tracer,
            built: std::cell::RefCell::default(),
        }
    }
}

impl trogonai_harness_agent::workspace_tools::WorkspaceTools for ComponentWorkspaceTools {
    fn rooted_at(
        &self,
        registry: &Registry,
        root: &Path,
    ) -> Result<Registry, trogonai_harness_agent::workspace_tools::WorkspaceToolsUnavailableError> {
        let unavailable = |reason: String| trogonai_harness_agent::workspace_tools::WorkspaceToolsUnavailableError {
            root: root.display().to_string(),
            reason,
        };
        if let Some(rebound) = self.built.borrow().get(root) {
            return Ok(trogonai_harness_agent::workspace_tools::replacing(registry, rebound));
        }
        let mut rebound = Registry::new();
        register_with(
            selected().map_err(unavailable)?,
            &mut rebound,
            root,
            Arc::clone(&self.clock),
            Arc::clone(&self.tracer),
        )
        .map_err(unavailable)?;
        let served = trogonai_harness_agent::workspace_tools::replacing(registry, &rebound);
        self.built.borrow_mut().insert(root.to_path_buf(), rebound);
        Ok(served)
    }
}

#[cfg(test)]
mod tests;
