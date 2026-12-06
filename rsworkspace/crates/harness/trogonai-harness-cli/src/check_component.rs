//! `run_check`: the checks the person declared, served by the `check-tool`
//! component.
//!
//! The tool exists only when the person's own settings declare a check. The
//! component is compiled then, admitted to the session's workspace with
//! processes limited to exactly the declared commands, and keeps its receipts
//! in the profile's `cache/check-receipts`, one directory per workspace, so a
//! pass recorded by one process is reused by the next while nothing it
//! depends on has changed.
//!
//! It comes from the directory `TROGONAI_AGENT_TOOL_COMPONENTS` names, when
//! that holds it, or else from the copy this binary carries.

mod constants;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub use constants::CHECK_COMPONENT;
use constants::{COMPILED, EMBEDDED, VARIABLE};
use trogonai_harness_config::Checks;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{Clock, Tracer};
use trogonai_harness_tool_roles::check_service::{CheckAdmission, CheckCatalog, DeclaredCheck, DirectoryCheckReceipts};
use trogonai_harness_tool_roles::process_service::{HostEnvironment, ProcessAdmission, ProcessLimits};
use trogonai_harness_tool_roles::tool_adapter::{
    compile_embedded_tool_components, compile_tool_components, component_tools,
};
use trogonai_harness_tool_roles::{CompiledToolRoles, NativeToolRoles, ToolComponentPath};
use trogonai_harness_tooling::Registry;

/// Adds `run_check` to `registry` for the checks `checks` declares, admitted
/// to `workspace`, keeping receipts under `profile` when there is one.
///
/// Does nothing when no check is declared.
///
/// # Errors
///
/// Returns the message to print when a declaration is invalid or the
/// component cannot be served; the session then has no `run_check`.
pub fn register(
    registry: &mut Registry,
    checks: Option<&Checks>,
    workspace: &Path,
    profile: Option<&Path>,
    environment: &dyn Environment,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<(), String> {
    let Some(checks) = checks.filter(|checks| !checks.checks().is_empty()) else {
        return Ok(());
    };
    let catalog = catalog(checks)?;
    let compiled = COMPILED
        .get_or_init(|| compile(environment))
        .as_ref()
        .map_err(Clone::clone)?;
    let receipts = receipts_directory(profile, workspace)
        .ok_or_else(|| "checks: no profile to keep check receipts in".to_owned())?;
    let process = ProcessAdmission {
        environment: HostEnvironment::from_environment(environment),
        limits: ProcessLimits::default(),
    };
    let roles = NativeToolRoles::from_compiled_admitted(
        Arc::clone(compiled),
        Some(workspace),
        Some(&process),
        None,
        None,
        None,
    )
    .map_err(|error| format!("checks: {error:#}"))?
    .with_checks(CheckAdmission {
        catalog: Arc::new(catalog),
        receipts: Arc::new(DirectoryCheckReceipts::new(receipts)),
    });
    component_tools(roles, clock, tracer)
        .map_err(|error| format!("checks: {error}"))?
        .register_into(registry)
        .map_err(|error| format!("checks: {error}"))
}

fn catalog(checks: &Checks) -> Result<CheckCatalog, String> {
    CheckCatalog::new(
        checks
            .checks()
            .iter()
            .map(|check| DeclaredCheck {
                name: check.name.clone(),
                description: check.description.clone(),
                program: PathBuf::from(&check.program),
                args: check.args.clone(),
                inputs: check.inputs.clone(),
                timeout: Duration::from_secs(check.timeout_secs),
            })
            .collect(),
    )
    .map_err(|error| format!("checks: {error}"))
}

fn compile(environment: &dyn Environment) -> Result<Arc<CompiledToolRoles>, String> {
    let directory = environment
        .var(VARIABLE)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(directory) = directory {
        let path = Path::new(&directory).join(CHECK_COMPONENT);
        if path.is_file() {
            let path = ToolComponentPath::new(path).map_err(|error| format!("{VARIABLE}: {error}"))?;
            return compile_tool_components(&[path]).map_err(|error| format!("{VARIABLE}: {error:#}"));
        }
    }
    let bytes = EMBEDDED.ok_or_else(|| {
        format!(
            "checks are declared, but this build carries no {CHECK_COMPONENT}; \
             run `mise run harness:components` and rebuild"
        )
    })?;
    compile_embedded_tool_components(&[(CHECK_COMPONENT, bytes)], None)
        .map_err(|error| format!("the built-in check component: {error:#}"))
}

/// `cache/check-receipts/<workspace digest>` in the profile. The digest of
/// the canonical root keeps two workspaces' receipts apart without putting a
/// path in a file name.
fn receipts_directory(profile: Option<&Path>, workspace: &Path) -> Option<PathBuf> {
    let profile = profile.filter(|profile| profile.is_absolute())?;
    let root = workspace.canonicalize().ok()?;
    let digest = trogonai_harness_types::hash::ContentHash::of(root.as_os_str().as_encoded_bytes());
    Some(profile.join("cache").join("check-receipts").join(digest.to_string()))
}

#[cfg(test)]
mod tests;
