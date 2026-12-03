use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use flate2::write::DeflateEncoder;
use serde_json::json;
use sha2::{Digest as _, Sha256};

use crate::sparse_disk::{chunk_count, content_digest};
use crate::{Compression, MachineError};

#[derive(Debug, thiserror::Error)]
pub enum DiskImportError {
    #[error("disk import I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Geometry(#[from] MachineError),
    #[error("cannot encode packed disk metadata: {0}")]
    Metadata(#[from] serde_json::Error),
    #[error("raw input must be an immutable regular file")]
    Source,
    #[error("packed disk exceeds the managed loader limits")]
    Capacity,
}

pub fn pack_raw_disk(input: &Path, output: &Path, chunk_bytes: u32) -> Result<[u8; 32], DiskImportError> {
    if !input.metadata()?.is_file() {
        return Err(DiskImportError::Source);
    }
    let mut input = File::open(input)?;
    let original = input.metadata()?;
    if !original.is_file() {
        return Err(DiskImportError::Source);
    }
    let size = original.len();
    let count = chunk_count(size, chunk_bytes)?;
    match output.symlink_metadata() {
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "destination exists").into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staging = tempfile::Builder::new();
    staging.prefix(".packed-disk-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(fs::Permissions::from_mode(0o700));
    }
    let staging = staging.tempdir_in(parent)?;
    let directory = staging.path().join("chunks");
    fs::create_dir(&directory)?;
    let mut buffer = vec![0; chunk_bytes as usize];
    let mut identities = Vec::new();
    let mut packed_bytes = 0_u64;
    for index in 0..count as u32 {
        let remaining = size - u64::from(index) * u64::from(chunk_bytes);
        let length = remaining.min(u64::from(chunk_bytes)) as usize;
        input.read_exact(&mut buffer[..length])?;
        if buffer[..length].iter().all(|&byte| byte == 0) {
            continue;
        }
        let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&buffer[..length])?;
        let packed = encoder.finish()?;
        packed_bytes += packed.len() as u64;
        if packed_bytes > 2 << 30 {
            return Err(DiskImportError::Capacity);
        }
        fs::write(directory.join(format!("{index}.bin")), &packed)?;
        identities.push((index, hex::encode(Sha256::digest(&packed))));
    }
    let final_meta = input.metadata()?;
    if final_meta.len() != size || original.modified()? != final_meta.modified()? {
        return Err(DiskImportError::Source);
    }
    let digest = content_digest(size, chunk_bytes, Compression::Deflate, &identities)?;
    let present: Vec<_> = identities.iter().map(|&(i, _)| i).collect();
    let manifest = serde_json::to_vec(
        &json!({"version":1,"totalBytes":size,"chunkSize":chunk_bytes,"compression":"deflate",
        "chunkPathTemplate":"chunks/{idx}.bin","presentChunks":present}),
    )?;
    if manifest.len() > 8 << 20 {
        return Err(DiskImportError::Capacity);
    }
    fs::write(staging.path().join("disk.json"), manifest)?;
    publish(staging.path(), output)?;
    drop(staging.keep());
    Ok(digest)
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn publish(staging: &Path, output: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    Ok(renameat_with(CWD, staging, CWD, output, RenameFlags::NOREPLACE)?)
}

#[cfg(windows)]
fn publish(staging: &Path, output: &Path) -> io::Result<()> {
    use windows::{Win32::Storage::FileSystem::MoveFileW, core::HSTRING};
    let from = HSTRING::from(staging.as_os_str());
    let to = HSTRING::from(output.as_os_str());
    if from.contains(&0) || to.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL in disk path"));
    }
    // MoveFileW requires a new destination even when two packers publish concurrently.
    // The Win32 binding wraps GetLastError in HRESULT_FROM_WIN32; std needs the original code.
    unsafe { MoveFileW(&from, &to) }.map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))
}

#[cfg(not(any(windows, target_os = "linux", target_vendor = "apple")))]
fn publish(_staging: &Path, _output: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic disk import requires Windows, macOS or Linux",
    ))
}

#[cfg(all(test, any(windows, target_os = "linux", target_vendor = "apple")))]
mod tests {
    use super::*;

    #[test]
    fn competing_imports_publish_one_complete_directory() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("raw");
        let output = temp.path().join("packed");
        fs::write(&input, [7; 8192])?;
        let barrier = std::sync::Barrier::new(2);
        let run = || {
            barrier.wait();
            pack_raw_disk(&input, &output, 4096)
        };
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(run);
            let second = run();
            (first.join(), second)
        });
        let results = [
            first.map_err(|_| io::Error::other("disk import thread panicked"))?,
            second,
        ];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(
            results
                .iter()
                .any(|r| matches!(r, Err(DiskImportError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists))
        );
        assert!(output.join("disk.json").is_file());
        assert!(output.join("chunks/0.bin").is_file());
        assert!(output.join("chunks/1.bin").is_file());
        assert_eq!(fs::read_dir(temp.path())?.count(), 2);
        Ok(())
    }
}
