//! The workspace file tools the native host serves.
//!
//! `read_file`, `list_files`, `grep_files` and `glob_files` run as wasm tool
//! components this crate carries (see `build.rs`), each admitted to the
//! session's workspace alone. The runtime has no file tools of its own, so a
//! build that does not carry the components refuses to open a session rather
//! than reach the workspace any other way.

use std::path::Path;
use std::sync::Arc;

use trogonai_harness_host::{Clock, DirectoryTree, FileSystem, Tracer};
use trogonai_harness_sdk::Error;
use trogonai_harness_tool_roles::tool_adapter::{compile_embedded_tool_components, component_tools};
use trogonai_harness_tool_roles::{CompiledToolRoles, NativeToolRoles};
use trogonai_harness_tooling::Registry;

mod constants;

use constants::{COMPILED, EMBEDDED, Embedded};

/// Registers the file tools into `tools`, admitted to `workspace`.
pub(crate) fn register(
    tools: &mut Registry,
    workspace: &Path,
    directories: Option<Arc<dyn DirectoryTree>>,
    files: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<(), Error> {
    let Some(components) = EMBEDDED else {
        return Err(missing());
    };
    let compiled = COMPILED
        .get_or_init(|| compile(components))
        .clone()
        .map_err(Error::Runtime)?;
    admit(compiled, tools, workspace, directories, files, clock, tracer)
}

pub(crate) fn register_writes(
    tools: &mut Registry,
    workspace: &Path,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<(), Error> {
    let components = constants::WRITE.ok_or_else(missing)?;
    let compiled = constants::COMPILED_WRITE
        .get_or_init(|| compile(components))
        .clone()
        .map_err(Error::Runtime)?;
    let roles = NativeToolRoles::from_compiled_admitted(compiled, Some(workspace), None, None, None, None)
        .map_err(|error| Error::Runtime(format!("workspace write component: {error:#}")))?;
    component_tools(roles, clock, tracer)
        .map_err(|error| Error::Runtime(error.to_string()))?
        .register_into(tools)
        .map_err(|error| Error::Runtime(error.to_string()))
}

/// Why a build without the components opens no session.
fn missing() -> Error {
    Error::Runtime("this build carries no file-tool components; run `mise run components` and rebuild".to_owned())
}

/// Admits `compiled` to `workspace` and registers its tools into `tools`.
///
/// With `directories`, the components reach the workspace through that tree
/// and `files`, the host's own, rather than this machine's filesystem.
fn admit(
    compiled: Arc<CompiledToolRoles>,
    tools: &mut Registry,
    workspace: &Path,
    directories: Option<Arc<dyn DirectoryTree>>,
    files: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<(), Error> {
    let mut roles = NativeToolRoles::from_compiled_admitted(compiled, Some(workspace), None, None, None, None)
        .map_err(|error| Error::Runtime(format!("the file-tool components: {error:#}")))?;
    if let Some(directories) = directories {
        roles = roles.with_host_files(directories, files);
    }
    component_tools(roles, clock, tracer)
        .map_err(|error| Error::Runtime(format!("the file-tool components: {error}")))?
        .register_into(tools)
        .map_err(|error| Error::Runtime(format!("the file-tool components: {error}")))
}

fn compile(components: &Embedded) -> Result<Arc<CompiledToolRoles>, String> {
    compile_embedded_tool_components(components, None).map_err(|error| format!("the file-tool components: {error:#}"))
}

#[cfg(test)]
mod tests;
