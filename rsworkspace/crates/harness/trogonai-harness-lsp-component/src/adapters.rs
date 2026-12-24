//! Host imports, shaped as the host capability traits the client is written
//! against. The WASI clocks are in the shared `wasi_clock` module.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::fs::{FileSystem, FsError, Metadata};
use trogonai_harness_host::process::{Command, ExitStatus, ParentEnvironment, ProcessError};
use trogonai_harness_host::{Attached, AttachedProcess, ChildOutput, ProcessAttach};
use trogonai_harness_types::FileIdentity;

use crate::bindings::trogonstack::trogonai_tool::execution_values as wit_exec;
use crate::bindings::trogonstack::trogonai_tool::process as wit_process;
use crate::bindings::trogonstack::trogonai_tool::types as wit_tool;
use crate::bindings::trogonstack::trogonai_tool::workspace_read;
use crate::constants::READ_CHUNK;

/// Starts servers through the host's `process` import.
///
/// The host decides whether a command may run; asking is all this does. The
/// child's standard output becomes the output stream the client reads, and its
/// standard error is left to the host, which bounds and keeps it.
pub struct WitProcesses;

#[async_trait]
impl ProcessAttach for WitProcesses {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        let program = command.program.clone();
        let running = wit_process::start(wit_exec::Command {
            program: command.program,
            args: command.args,
            cwd: command.cwd.map(|cwd| cwd.to_string_lossy().into_owned()),
            env: command.env.into_iter().collect(),
            parent_environment: match command.parent_environment {
                ParentEnvironment::Kept => wit_exec::ParentEnvironment::Kept,
                ParentEnvironment::Cleared => wit_exec::ParentEnvironment::Cleared,
            },
            // A language server lives as long as the session; the host's
            // language-server policy bounds it instead.
            timeout_millis: None,
            stdin: None,
        })
        .await
        .map_err(|error| start_error(&program, error))?;
        let events = running.events().map_err(|error| start_error(&program, error))?;
        let output: ChildOutput = Box::pin(futures_util::stream::unfold(
            (events, program.clone()),
            |(mut events, program)| async move {
                loop {
                    match events.next().await {
                        Some(Ok(wit_process::Event::Stdout(chunk))) => {
                            return Some((Ok(chunk.bytes.into()), (events, program)));
                        }
                        Some(Ok(wit_process::Event::Stderr(_))) => {}
                        Some(Ok(wit_process::Event::Exited(_))) | None => return None,
                        Some(Err(error)) => {
                            let error = start_error(&program, error);
                            return Some((Err(error), (events, program)));
                        }
                    }
                }
            },
        ));
        Ok(Attached {
            process: Box::new(WitChild { running, program }),
            output,
        })
    }
}

fn start_error(program: &str, error: wit_exec::ExecutionError) -> ProcessError {
    match error {
        wit_exec::ExecutionError::NotFound => ProcessError::NotFound(program.to_owned()),
        wit_exec::ExecutionError::Cancelled => ProcessError::Cancelled,
        wit_exec::ExecutionError::TimedOut => ProcessError::Timeout(Duration::ZERO),
        other => ProcessError::SpawnFailed(format!("{program}: {other:?}")),
    }
}

struct WitChild {
    running: wit_process::RunningCommand,
    program: String,
}

#[async_trait]
impl AttachedProcess for WitChild {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), ProcessError> {
        self.running
            .write_input(bytes.to_vec())
            .await
            .map_err(|error| start_error(&self.program, error))
    }

    async fn close_input(&mut self) {
        let _ = self.running.close_input().await;
    }

    async fn terminate(&mut self) {
        self.running.cancel();
    }

    async fn reap(&mut self) -> Option<ExitStatus> {
        match self.running.wait().await {
            Ok(wit_exec::ExitStatus::Code(code)) => Some(ExitStatus::Code(code)),
            Ok(wit_exec::ExitStatus::Signal(signal)) => {
                Some(ExitStatus::Signal(i32::try_from(signal).unwrap_or(i32::MAX)))
            }
            Err(_) => None,
        }
    }
}

/// Reads files through the host's `workspace-read` import.
///
/// The client names files by absolute path, because that is what servers are
/// told. Each path is read through the workspace id of the root that contains
/// it, relative to that root; a path under no root is not read at all. Only
/// reading and asking about entries are offered: the client never writes.
pub struct WitWorkspaceFiles {
    roots: Vec<(PathBuf, String)>,
}

impl WitWorkspaceFiles {
    pub fn new(roots: Vec<(PathBuf, String)>) -> Self {
        Self { roots }
    }

    fn workspace_path(&self, path: &Path) -> Result<wit_tool::WorkspacePath, FsError> {
        let (_, id, relative) = self
            .roots
            .iter()
            .filter_map(|(root, id)| Some((root, id, path.strip_prefix(root).ok()?)))
            .max_by_key(|(root, _, _)| root.components().count())
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))?;
        let relative = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        Ok(wit_tool::WorkspacePath {
            workspace_id: id.clone(),
            relative_path: relative,
        })
    }
}

fn read_error(path: &Path, error: wit_tool::WorkspaceError) -> FsError {
    match error {
        wit_tool::WorkspaceError::NotFound => FsError::NotFound(path.to_path_buf()),
        wit_tool::WorkspaceError::PermissionDenied | wit_tool::WorkspaceError::EscapedRoot => {
            FsError::PermissionDenied(path.to_path_buf())
        }
        _ => FsError::Unsupported,
    }
}

#[async_trait]
impl FileSystem for WitWorkspaceFiles {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        let file = workspace_read::open(self.workspace_path(path)?)
            .await
            .map_err(|error| read_error(path, error))?;
        let mut contents = Vec::new();
        loop {
            let offset = u64::try_from(contents.len()).unwrap_or(u64::MAX);
            let chunk = file
                .read(offset, READ_CHUNK)
                .await
                .map_err(|error| read_error(path, error))?;
            if chunk.is_empty() {
                return Ok(contents);
            }
            contents.extend(chunk);
        }
    }

    async fn write(&self, _path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        let metadata = workspace_read::stat(self.workspace_path(path)?)
            .await
            .map_err(|error| read_error(path, error))?;
        Ok(Metadata {
            is_dir: metadata.kind == workspace_read::EntryKind::Directory,
            is_file: metadata.kind == workspace_read::EntryKind::File,
            len: metadata.len,
            modified: None,
        })
    }

    async fn read_dir(&self, _path: &Path) -> Result<Vec<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove_dir(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn create_dir_all(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn rename(&self, _from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn canonicalize(&self, _path: &Path) -> Result<PathBuf, FsError> {
        Err(FsError::Unsupported)
    }

    async fn read_link(&self, _path: &Path) -> Result<Option<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn entry_identity(&self, _path: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
}
