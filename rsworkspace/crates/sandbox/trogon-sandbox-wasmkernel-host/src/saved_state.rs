use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use trogon_sandbox_contract::Digest;
use wasmkernel_sandbox::{Sandbox, Snapshot};

use crate::constants::{OUTPUT_CHUNK_BYTES, SAVE_ZSTD_LEVEL};
use crate::private_dir::PrivateDir;
use crate::request_error::RequestError;
use crate::saved_state_error::SavedStateError;

/// A saved sandbox on the host's file system: its memory, files and processes.
#[derive(Debug)]
pub(crate) struct SavedState {
    pub(crate) file: PathBuf,
    pub(crate) sha256: Digest,
    pub(crate) bytes: u64,
}

impl SavedState {
    /// Saves the sandbox under a new name in `state_dir`. The sandbox runs on.
    pub(crate) fn save(sandbox: &Sandbox, state_dir: &PrivateDir) -> Result<Self, RequestError> {
        let snapshot = sandbox.snapshot()?;
        let file = claim_file(state_dir.path())?;
        match write(&snapshot, &file) {
            Ok((sha256, bytes)) => Ok(Self { file, sha256, bytes }),
            Err(e) => {
                let _ = fs::remove_file(&file);
                Err(e.into())
            }
        }
    }
}

/// Reads the saved state in `file`, which must have the digest `expected`.
///
/// It is copied into the lease's own folder first, so the bytes that were checked are the bytes that are restored.
pub(crate) fn load(
    file: &Path,
    expected: &Digest,
    memory_mib: u64,
    state_dir: &PrivateDir,
) -> Result<Snapshot, SavedStateError> {
    let copy = state_dir.path().join("restore.kwsnap.zst");
    let loaded = load_copy(file, expected, &copy);
    let snapshot = match (loaded, fs::remove_file(&copy)) {
        (Ok(_), Err(e)) => return Err(e.into()),
        (loaded, _) => loaded?,
    };
    // wasmkernel gives a restored guest the memory it was saved with and ignores the configured size, which would let
    // a saved state exceed what the operator set for this host.
    let (saved, expected) = (snapshot.memory_bytes(), memory_mib << 20);
    if saved != expected {
        return Err(SavedStateError::Memory { saved, expected });
    }
    Ok(snapshot)
}

fn load_copy(file: &Path, expected: &Digest, copy: &Path) -> Result<Snapshot, SavedStateError> {
    let got = copy_hashed(&mut File::open(file)?, &mut File::create_new(copy)?)?;
    if got != *expected {
        return Err(SavedStateError::Digest {
            got,
            expected: expected.clone(),
        });
    }
    Snapshot::read_file(copy).map_err(|e| SavedStateError::Unreadable(e.to_string()))
}

/// Takes a name no other save has. Two saves can run at once, so the empty file claims the name for one of them.
fn claim_file(folder: &Path) -> io::Result<PathBuf> {
    let mut n = 1_u64;
    loop {
        let file = folder.join(format!("save-{n}.kwsnap.zst"));
        match File::create_new(&file) {
            Ok(_) => return Ok(file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

fn write(snapshot: &Snapshot, file: &Path) -> io::Result<(Digest, u64)> {
    let bytes = snapshot.write_file_zstd(file, SAVE_ZSTD_LEVEL)?;
    let sha256 = copy_hashed(&mut File::open(file)?, &mut io::sink())?;
    Ok((sha256, bytes))
}

fn copy_hashed(from: &mut impl Read, to: &mut impl Write) -> io::Result<Digest> {
    let mut hash = Sha256::new();
    let mut chunk = vec![0; OUTPUT_CHUNK_BYTES];
    loop {
        let n = match from.read(&mut chunk) {
            Ok(0) => return Ok(Digest::from_sha256(hash.finalize().into())),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let read = chunk.get(..n).unwrap_or_default();
        hash.update(read);
        to.write_all(read)?;
    }
}

#[cfg(test)]
mod tests;
