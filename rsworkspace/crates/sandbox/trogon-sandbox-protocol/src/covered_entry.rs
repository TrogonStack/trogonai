use trogon_sandbox_contract::FsPathEntry;

use crate::CompiledFsEntry;

/// An entry of a list that another entry of the same list already covers.
///
/// In a list where any entry covering a path decides it, such as the write lists of an
/// [`FsPolicy`](trogon_sandbox_contract::FsPolicy), the covered entry decides nothing.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct CoveredEntry {
    /// The position of the entry that decides nothing.
    pub covered: usize,
    /// The position of an entry that covers every path it names.
    pub by: usize,
}

impl CoveredEntry {
    /// The first named entry of `entries` that another entry covers.
    ///
    /// Only a name can be shown covered: whether one pattern covers everything another matches is not worked out.
    /// Of two entries that name the same path, the later one is the covered one.
    pub fn first_in(entries: &[FsPathEntry]) -> Option<Self> {
        let compiled: Vec<CompiledFsEntry> = entries.iter().map(CompiledFsEntry::new).collect();
        entries.iter().enumerate().find_map(|(covered, entry)| {
            let FsPathEntry::Literal { path, .. } = entry else {
                return None;
            };
            entries
                .iter()
                .zip(&compiled)
                .enumerate()
                .find(|(by, (other, cover))| {
                    let same_path =
                        matches!(other, FsPathEntry::Literal { path: other_path, .. } if other_path == path);
                    *by != covered && cover.covers(path) && !(same_path && *by > covered)
                })
                .map(|(by, _)| Self { covered, by })
        })
    }
}
