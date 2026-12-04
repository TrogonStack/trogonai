//! The `workspace-read` import as the language-server component sees it.
//!
//! The component reads the files it tells servers about, and nothing else: no
//! listing, no writing. The contract checker shares this host with listing
//! turned on, so it can find what a glob protects; it still cannot write. A path is a workspace id the host minted plus a path
//! relative to that root, and it is only read when, after every link is
//! followed, it still lands inside the root.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, PathBuf};

use wasmtime::component::{Accessor, HasSelf, Resource};

use super::bindings::trogonstack::trogonai_tool::types as wit_types;
use super::bindings::trogonstack::trogonai_tool::workspace_read as wit_read;

mod constants;
use constants::{MAX_LISTED_ENTRIES, MAX_READ_BYTES};

/// The read-only workspace host for one component instance.
pub(crate) struct LspReads {
    /// Workspace id to canonical root.
    roots: BTreeMap<String, PathBuf>,
    next: u32,
    open: HashMap<u32, PathBuf>,
    /// Whether directories may be listed. A language-server client is never
    /// given this; a contract checker needs it to find what a glob protects.
    listing: bool,
}

impl LspReads {
    /// Reads under `roots`, keyed by the ids the guest is told.
    pub(crate) fn new(roots: impl IntoIterator<Item = (String, PathBuf)>) -> Self {
        Self {
            roots: roots
                .into_iter()
                .map(|(id, root)| {
                    let canonical = std::fs::canonicalize(&root).unwrap_or(root);
                    (id, canonical)
                })
                .collect(),
            next: 0,
            open: HashMap::new(),
            listing: false,
        }
    }

    /// Reads under `roots` that may also list directories inside them.
    pub(crate) fn listing(roots: impl IntoIterator<Item = (String, PathBuf)>) -> Self {
        Self {
            listing: true,
            ..Self::new(roots)
        }
    }

    /// One directory level by name and kind, links reported as links.
    fn entries(
        &self,
        path: &wit_types::WorkspacePath,
        max_entries: u32,
    ) -> Result<wit_read::NamedEntries, wit_types::WorkspaceError> {
        if !self.listing {
            return Err(wit_types::WorkspaceError::Unsupported);
        }
        let real = self.resolve(path)?;
        if !std::fs::metadata(&real).map_err(io_error)?.is_dir() {
            return Err(wit_types::WorkspaceError::WrongKind);
        }
        let limit = usize::try_from(max_entries)
            .unwrap_or(usize::MAX)
            .min(MAX_LISTED_ENTRIES);
        let mut entries = Vec::new();
        let mut truncated = false;
        for entry in std::fs::read_dir(&real).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            // A name that is not text cannot be named back to this host, so
            // it is left out rather than handed over mangled.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if entries.len() == limit {
                truncated = true;
                break;
            }
            let file_type = entry.file_type().map_err(io_error)?;
            let kind = if file_type.is_symlink() {
                wit_read::EntryKind::Symlink
            } else if file_type.is_dir() {
                wit_read::EntryKind::Directory
            } else if file_type.is_file() {
                wit_read::EntryKind::File
            } else {
                wit_read::EntryKind::Other
            };
            entries.push(wit_read::NamedEntry { name, kind });
        }
        if !truncated {
            entries.sort_by(|left, right| left.name.cmp(&right.name));
        }
        Ok(wit_read::NamedEntries { entries, truncated })
    }

    /// Where `path` really lands, if that is inside its root.
    pub(crate) fn resolve(&self, path: &wit_types::WorkspacePath) -> Result<PathBuf, wit_types::WorkspaceError> {
        let root = self
            .roots
            .get(&path.workspace_id)
            .ok_or(wit_types::WorkspaceError::NotFound)?;
        let relative = PathBuf::from(&path.relative_path);
        if !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(wit_types::WorkspaceError::EscapedRoot);
        }
        let real = std::fs::canonicalize(root.join(relative)).map_err(io_error)?;
        if !real.starts_with(root) {
            return Err(wit_types::WorkspaceError::EscapedRoot);
        }
        Ok(real)
    }
}

fn io_error(error: std::io::Error) -> wit_types::WorkspaceError {
    match error.kind() {
        std::io::ErrorKind::NotFound => wit_types::WorkspaceError::NotFound,
        std::io::ErrorKind::PermissionDenied => wit_types::WorkspaceError::PermissionDenied,
        _ => wit_types::WorkspaceError::Failed,
    }
}

fn metadata(path: &PathBuf) -> Result<wit_read::Metadata, wit_types::WorkspaceError> {
    let metadata = std::fs::metadata(path).map_err(io_error)?;
    let kind = if metadata.is_file() {
        wit_read::EntryKind::File
    } else if metadata.is_dir() {
        wit_read::EntryKind::Directory
    } else {
        wit_read::EntryKind::Other
    };
    Ok(wit_read::Metadata {
        kind,
        len: metadata.len(),
        modified_unix_millis: metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok()),
        revision: wit_types::WorkspaceRevision {
            identity: Vec::new(),
            content: Vec::new(),
        },
    })
}

fn read_range(path: &PathBuf, offset: u64, max: u32) -> Result<Vec<u8>, wit_types::WorkspaceError> {
    let limit = usize::try_from(max).unwrap_or(usize::MAX).min(MAX_READ_BYTES);
    let mut file = std::fs::File::open(path).map_err(io_error)?;
    file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
    let mut bytes = Vec::with_capacity(limit.min(64 * 1024));
    file.take(u64::try_from(limit).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    Ok(bytes)
}

type ReadData = HasSelf<LspReads>;

fn with_reads<T, R>(accessor: &Accessor<T, ReadData>, operation: impl FnOnce(&mut LspReads) -> R) -> R {
    accessor.with(|mut access| operation(access.get()))
}

/// Adds the `workspace-read` import, served by the reads `get` reaches.
pub(crate) fn add_to_linker<T: Send>(
    linker: &mut wasmtime::component::Linker<T>,
    get: fn(&mut T) -> &mut LspReads,
) -> wasmtime::Result<()> {
    wit_read::add_to_linker::<T, ReadData>(linker, get)
}

impl wit_read::Host for LspReads {
    /// A language server reads only the workspace it was started in; no call
    /// admits an external target to it.
    fn target(&mut self) -> Option<wit_read::AdmittedTarget> {
        None
    }
}

impl wit_read::HostFile for LspReads {
    fn drop(&mut self, file: Resource<wit_read::File>) -> wasmtime::Result<()> {
        self.open.remove(&file.rep());
        Ok(())
    }
}

impl<T: Send> wit_read::HostFileWithStore<T> for ReadData {
    fn metadata(
        accessor: &Accessor<T, Self>,
        file: Resource<wit_read::File>,
    ) -> impl Future<Output = Result<wit_read::Metadata, wit_types::WorkspaceError>> + Send {
        let path = with_reads(accessor, |reads| reads.open.get(&file.rep()).cloned());
        async move { metadata(&path.ok_or(wit_types::WorkspaceError::Conflict)?) }
    }

    fn read(
        accessor: &Accessor<T, Self>,
        file: Resource<wit_read::File>,
        offset: u64,
        max_bytes: u32,
    ) -> impl Future<Output = Result<Vec<u8>, wit_types::WorkspaceError>> + Send {
        let path = with_reads(accessor, |reads| reads.open.get(&file.rep()).cloned());
        async move { read_range(&path.ok_or(wit_types::WorkspaceError::Conflict)?, offset, max_bytes) }
    }
}

impl<T: Send> wit_read::HostWithStore<T> for ReadData {
    fn open(
        accessor: &Accessor<T, Self>,
        path: wit_types::WorkspacePath,
    ) -> impl Future<Output = Result<Resource<wit_read::File>, wit_types::WorkspaceError>> + Send {
        let opened = with_reads(accessor, |reads| {
            let real = reads.resolve(&path)?;
            if !std::fs::metadata(&real).map_err(io_error)?.is_file() {
                return Err(wit_types::WorkspaceError::WrongKind);
            }
            let id = reads.next;
            reads.next = reads
                .next
                .checked_add(1)
                .ok_or(wit_types::WorkspaceError::LimitExceeded)?;
            reads.open.insert(id, real);
            Ok(Resource::new_own(id))
        });
        async move { opened }
    }

    fn stat(
        accessor: &Accessor<T, Self>,
        path: wit_types::WorkspacePath,
    ) -> impl Future<Output = Result<wit_read::Metadata, wit_types::WorkspaceError>> + Send {
        let stat = with_reads(accessor, |reads| reads.resolve(&path).and_then(|real| metadata(&real)));
        async move { stat }
    }

    fn directory(
        _accessor: &Accessor<T, Self>,
        _path: wit_types::WorkspacePath,
        _page: wit_types::PageRequest,
    ) -> impl Future<Output = Result<wit_read::DirectoryPage, wit_types::WorkspaceError>> + Send {
        std::future::ready(Err(wit_types::WorkspaceError::Unsupported))
    }

    fn entries(
        accessor: &Accessor<T, Self>,
        path: wit_types::WorkspacePath,
        max_entries: u32,
    ) -> impl Future<Output = Result<wit_read::NamedEntries, wit_types::WorkspaceError>> + Send {
        let listed = with_reads(accessor, |reads| reads.entries(&path, max_entries));
        async move { listed }
    }
}

#[cfg(test)]
mod tests;
