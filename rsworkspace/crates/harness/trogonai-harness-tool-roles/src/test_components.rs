//! The real file-tool components, for other crates' tests.
//!
//! The file tools have no native implementation, so a test that needs one
//! serves the component that `mise run harness:components` builds into the
//! workspace's `target/components`, admitted to the test's workspace and
//! reading through the test host's own directory tree, such as a
//! `MemoryFileSystem`. A checkout that has not built them gets `None`, and the
//! test skips, saying so, as the other component tests do.
//!
//! A crate that depends on this one from outside the workspace, such as a git
//! dependency, builds its components somewhere else, so
//! `TROGONAI_HARNESS_COMPONENTS_DIR` at compile time names that directory
//! instead.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::{DirectoryTree, FileSystem, Tracer};
use trogonai_harness_tooling::Registry;

use crate::tool_adapter::{compile_tool_components, component_tools};
use crate::{CompiledToolRoles, NativeToolRoles, ToolComponentPath};

mod constants;
use constants::ARTIFACTS;
pub use constants::FILE_TOOLS;

/// Compiled sets, keyed by the tools they serve, so a test process compiles
/// each set once.
static COMPILED: Mutex<Option<HashMap<Vec<String>, Arc<CompiledToolRoles>>>> = Mutex::new(None);

/// Registers the components serving `names` into `registry`, admitted to
/// `workspace` and reaching it through `directories` and `files`, the same
/// files by path, such as one `MemoryFileSystem` passed as both.
///
/// Returns `false`, after saying why, when the components are not built.
///
/// # Panics
///
/// When a name is not a file tool, or a built component is refused: either is
/// a broken test, not a missing build.
#[must_use]
pub fn register_file_tools(
    registry: &mut Registry,
    names: &[&str],
    workspace: &Path,
    directories: Arc<dyn DirectoryTree>,
    files: Arc<dyn FileSystem>,
) -> bool {
    let Some(compiled) = compiled(names) else {
        let _ = writeln!(
            io::stderr(),
            "skipping: needs the tool components; run mise run harness:components"
        );
        return false;
    };
    let roles = NativeToolRoles::from_compiled_admitted(compiled, Some(workspace), None, None, None, None)
        .expect("the components are admitted to the workspace")
        .with_host_files(directories, files);
    component_tools(roles, Arc::new(FixedClock::new()), Arc::new(Tracer::disabled()))
        .expect("the components describe file tools")
        .register_into(registry)
        .expect("the file tools have distinct names");
    true
}

/// Where the built components are: the override set at compile time, or this
/// workspace's `target/components`.
fn components_directory() -> PathBuf {
    option_env!("TROGONAI_HARNESS_COMPONENTS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
        PathBuf::from,
    )
}

fn compiled(names: &[&str]) -> Option<Arc<CompiledToolRoles>> {
    let directory = components_directory();
    let paths: Vec<PathBuf> = names
        .iter()
        .map(|name| {
            let (_, artifact) = ARTIFACTS
                .iter()
                .find(|(tool, _)| tool == name)
                .unwrap_or_else(|| panic!("{name} is not a file tool"));
            directory.join(artifact)
        })
        .collect();
    if !paths.iter().all(|path| path.is_file()) {
        return None;
    }
    let key: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    let mut cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(compiled) = cache.get(&key) {
        return Some(Arc::clone(compiled));
    }
    let paths: Vec<ToolComponentPath> = paths
        .into_iter()
        .map(|path| ToolComponentPath::new(path).expect("a component path"))
        .collect();
    let compiled = compile_tool_components(&paths).expect("the built components load");
    cache.insert(key, Arc::clone(&compiled));
    Some(compiled)
}

#[cfg(test)]
mod tests;
