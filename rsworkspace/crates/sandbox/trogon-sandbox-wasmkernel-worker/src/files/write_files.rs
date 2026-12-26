use trogon_sandbox_contract::{FileOp, SandboxFileWrite, WriteFilesRequest, WriteFilesResponse};
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::files::file_path::place;
use crate::files::write::Write;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

/// Writes the files in their order and stops at the first that fails. The ones before it stay written.
pub(crate) async fn write_files(lease: &Lease, request: WriteFilesRequest) -> WriteFilesResponse {
    match write(lease, request).await {
        Ok(()) => WriteFilesResponse::Written,
        Err(error) => WriteFilesResponse::Denied(error.denial()),
    }
}

async fn write(lease: &Lease, request: WriteFilesRequest) -> Result<(), FileError> {
    let (who, folder) = place(&lease.spec, request.as_user.as_ref())?;
    let mut files = Vec::with_capacity(request.files.len());
    // Every path is checked before the first file is touched.
    for file in request.files {
        files.push((FilePath::new(folder, &file.path)?.below_root()?, file));
    }
    for (path, file) in files {
        write_file(lease, who, &path, file).await?;
    }
    Ok(())
}

/// The host takes so many bytes at once, so a larger file goes in parts.
async fn write_file(lease: &Lease, who: Who, path: &FilePath, file: SandboxFileWrite) -> Result<(), FileError> {
    let most = usize::try_from(FileOp::MAX_WRITE_BYTES).unwrap_or(usize::MAX);
    let mut content = file.content;
    let mut offset = 0;
    loop {
        let rest = content.split_off(content.len().min(most));
        let write = Write {
            offset,
            truncate: offset == 0,
            mode: file.mode,
            make_folders: offset == 0,
        };
        offset += content.len() as u64;
        write.apply(lease, who, path, content).await?;
        if rest.is_empty() {
            return Ok(());
        }
        content = rest;
    }
}
