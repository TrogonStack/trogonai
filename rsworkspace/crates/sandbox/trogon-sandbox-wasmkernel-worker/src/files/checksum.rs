use trogon_sandbox_contract::{FileOpResponse, FileSha256};
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::constants::SHORT_ANSWER_BYTES;
use crate::files::constants::CHECKSUM;
use crate::files::read::{Range, shell_number};
use crate::files::script_check::checked;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

pub(super) async fn checksum(
    lease: &Lease,
    who: Who,
    path: &FilePath,
    offset: u64,
    length: Option<u64>,
) -> Result<FileOpResponse, FileError> {
    let length = length.map(shell_number).unwrap_or_default();
    let args = [path.absolute(), &shell_number(offset), &length];
    let output = lease
        .script(CHECKSUM, &args, Vec::new(), who, SHORT_ANSWER_BYTES)
        .await?;
    let range = Range::parse(checked(output, path)?.stdout)?;
    let digest = String::from_utf8_lossy(&range.rest);
    let digest = digest.split(' ').next().unwrap_or_default();
    Ok(FileOpResponse::Checksum {
        sha256: FileSha256::new(digest).map_err(|_| FileError::Unreadable)?,
        bytes: range.wanted,
        total_size: range.file_bytes,
    })
}
