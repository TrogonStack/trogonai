//! Paths for re-execing this process and for another process to launch it.

use std::path::{Path, PathBuf};

use crate::env::Environment;
use crate::fs::FileSystem;
use crate::process_lineage::ProcessLineage;
use crate::trace::Tracer;
use crate::{ExecutablePathError, OperatingSystem, RunningExecutable, trace_log};

mod constants;
pub use constants::{LINUX_SELF_EXE, TEST_PRODUCT_EXE_VAR};

/// Returns a path that re-execs this process.
///
/// On Linux the answer is always [`LINUX_SELF_EXE`], so replacing the on-disk binary does not
/// break later spawns.
///
/// # Errors
///
/// Returns [`ExecutablePathError`] when the host cannot say where this program
/// is running from on a platform that asks.
pub fn path_for_reexec(
    executable: &dyn RunningExecutable,
    os: OperatingSystem,
    test_override: Option<&Path>,
) -> Result<PathBuf, ExecutablePathError> {
    if let Some(path) = test_override {
        return Ok(path.to_path_buf());
    }
    production_path_for_reexec(executable, os)
}

fn production_path_for_reexec(
    executable: &dyn RunningExecutable,
    os: OperatingSystem,
) -> Result<PathBuf, ExecutablePathError> {
    if os == OperatingSystem::Linux {
        return Ok(PathBuf::from(LINUX_SELF_EXE));
    }
    executable.path()
}

/// Returns a path another process can use to launch trogonai.
///
/// On Linux the on-disk path is preferred when it still opens; otherwise the answer is
/// `/proc/<pid>/exe`.
///
/// # Errors
///
/// Returns [`ExecutablePathError`] when the host cannot name this process or
/// its executable on a platform that needs both.
pub async fn path_for_peer_reexec(
    executable: &dyn RunningExecutable,
    files: &dyn FileSystem,
    lineage: &dyn ProcessLineage,
    tracer: &Tracer,
    os: OperatingSystem,
    test_override: Option<&Path>,
) -> Result<PathBuf, ExecutablePathError> {
    if let Some(path) = test_override {
        return Ok(path.to_path_buf());
    }
    production_path_for_peer_reexec(executable, files, lineage, tracer, os).await
}

async fn production_path_for_peer_reexec(
    executable: &dyn RunningExecutable,
    files: &dyn FileSystem,
    lineage: &dyn ProcessLineage,
    tracer: &Tracer,
    os: OperatingSystem,
) -> Result<PathBuf, ExecutablePathError> {
    if os == OperatingSystem::Linux {
        let pid = lineage.own_pid().ok_or(ExecutablePathError::NotFound)?;
        match executable.path() {
            Ok(resolved) => {
                if on_disk_path_is_executable(files, &resolved).await {
                    return Ok(resolved);
                }
                trace_log!(
                    tracer,
                    "self_exe",
                    "peer re-exec falling back to /proc/{}/exe on-disk={}",
                    pid.get(),
                    resolved.display()
                );
            }
            Err(error) => {
                trace_log!(
                    tracer,
                    "self_exe",
                    "peer re-exec falling back to /proc/{}/exe reason={error}",
                    pid.get()
                );
            }
        }
        return Ok(PathBuf::from(format!("/proc/{}/exe", pid.get())));
    }
    executable.path()
}

/// Whether `path` names a regular file the host can open.
///
/// Relative paths are refused.
async fn on_disk_path_is_executable(files: &dyn FileSystem, path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    files.metadata(path).await.is_ok()
}

/// Whether two paths name the same file.
///
/// Used to pin Linux procfs behaviour in tests.
#[cfg(all(test, feature = "memory"))]
async fn same_file(files: &dyn FileSystem, left: &Path, right: &Path) -> bool {
    let Ok(left_id) = files.entry_identity(left).await else {
        return false;
    };
    let Ok(right_id) = files.entry_identity(right).await else {
        return false;
    };
    left_id.device == right_id.device && left_id.inode == right_id.inode
}

/// Reads the test-only product executable override from the environment.
#[must_use]
pub fn test_product_exe_from(environment: &dyn Environment) -> Option<PathBuf> {
    let value = environment.var(TEST_PRODUCT_EXE_VAR)?;
    if value.is_empty() {
        return None;
    }
    Some(PathBuf::from(value))
}

#[cfg(all(test, feature = "memory"))]
mod tests;
