use serde::{Deserialize, Serialize};

#[cfg(all(target_os = "macos", feature = "native"))]
mod native;
#[cfg(all(target_os = "macos", feature = "native"))]
pub use native::{IndexPreparationError, seed_index, verify_checkout, witness_checkout, witness_clone};

/// Index bytes and tracked-file metadata recorded before a clone can be used.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IndexWitness {
    index_sha256: [u8; 32],
    files: Vec<TrackedFile>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrackedFile {
    path: String,
    stat: FileStat,
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileStat {
    device: u64,
    inode: u64,
    uid: u32,
    gid: u32,
    mode: u32,
    size: u32,
    mtime: i64,
    mtime_ns: u32,
    ctime: i64,
    ctime_ns: u32,
}

/// Bounds the authenticated worker-to-guest preparation request.
pub const MAX_INDEX_PREPARATION_BYTES: usize = 512 * 1024;
