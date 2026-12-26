use trogon_sandbox_contract::{ReadFileRequest, ReadFileResponse};

use crate::constants::MAX_READ_BYTES;
use crate::files::constants::READ_WHOLE;
use crate::files::file_path::place;
use crate::files::read::read_range;
use crate::files::script_check::checked;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

pub(crate) async fn read_file(lease: &Lease, request: &ReadFileRequest) -> ReadFileResponse {
    match read(lease, request).await {
        Ok(data) => ReadFileResponse::Content { data },
        Err(FileError::NotFound { .. }) => ReadFileResponse::NotFound,
        Err(error) => ReadFileResponse::Denied(error.denial()),
    }
}

async fn read(lease: &Lease, request: &ReadFileRequest) -> Result<Vec<u8>, FileError> {
    let (who, folder) = place(&lease.spec, request.as_user.as_ref())?;
    let path = FilePath::new(folder, &request.path)?;
    let most = MAX_READ_BYTES + 1;
    let args = [path.absolute(), &most.to_string()];
    let output = lease.script(READ_WHOLE, &args, Vec::new(), who, most).await?;
    let data = checked(output, &path)?.stdout;
    if data.len() > MAX_READ_BYTES {
        return Err(FileError::TooLarge {
            path: request.path.clone(),
            bytes: read_range(lease, who, &path, 0, None, 0).await?.file_bytes,
            max: MAX_READ_BYTES as u64,
        });
    }
    Ok(data)
}
