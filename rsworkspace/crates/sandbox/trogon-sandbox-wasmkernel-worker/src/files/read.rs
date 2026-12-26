use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use trogon_sandbox_contract::{Base64Data, FileOp, FileOpResponse, FileReadEnd, FileResultTruncation};
use trogon_sandbox_file_ops::FileOpError;
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::constants::SHORT_ANSWER_BYTES;
use crate::files::constants::READ;
use crate::files::script_check::checked;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

/// Part of a file and the numbers of the range it was asked for.
pub(super) struct Range {
    pub(super) file_bytes: u64,
    /// The bytes the range covers in the file, before any limit.
    pub(super) wanted: u64,
    pub(super) rest: Vec<u8>,
}

impl Range {
    /// Reads the two lines a range script prints first.
    pub(super) fn parse(output: Vec<u8>) -> Result<Self, FileError> {
        let mut lines = output.splitn(3, |byte| *byte == b'\n');
        let mut number = || -> Option<u64> { std::str::from_utf8(lines.next()?).ok()?.parse().ok() };
        let (file_bytes, wanted) = number().zip(number()).ok_or(FileError::Unreadable)?;
        let rest = lines.next().map(<[u8]>::len).unwrap_or_default();
        let mut output = output;
        Ok(Self {
            file_bytes,
            wanted,
            rest: output.split_off(output.len() - rest),
        })
    }
}

/// `offset` as the guest's shell can hold it, a signed number of 64 bits. No file reaches past it.
pub(super) fn shell_number(offset: u64) -> String {
    offset.min(i64::MAX as u64).to_string()
}

pub(super) async fn read(
    lease: &Lease,
    who: Who,
    path: &FilePath,
    offset: u64,
    length: Option<u64>,
    max_bytes: Option<u64>,
) -> Result<FileOpResponse, FileError> {
    let max = max_bytes.unwrap_or(FileOp::MAX_READ_BYTES).min(FileOp::MAX_READ_BYTES);
    let range = read_range(lease, who, path, offset, length, max).await?;
    let end = offset.saturating_add(range.rest.len() as u64);
    Ok(FileOpResponse::Content {
        data: Base64Data::new(STANDARD.encode(&range.rest)).map_err(FileOpError::from)?,
        offset,
        total_size: range.file_bytes,
        eof: FileReadEnd::from(end >= range.file_bytes),
        truncated: FileResultTruncation::from((range.rest.len() as u64) < range.wanted),
    })
}

pub(super) async fn read_range(
    lease: &Lease,
    who: Who,
    path: &FilePath,
    offset: u64,
    length: Option<u64>,
    max_bytes: u64,
) -> Result<Range, FileError> {
    let length = length.map(shell_number).unwrap_or_default();
    let args = [path.absolute(), &shell_number(offset), &length, &max_bytes.to_string()];
    let most = usize::try_from(max_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(SHORT_ANSWER_BYTES);
    let output = lease.script(READ, &args, Vec::new(), who, most).await?;
    Range::parse(checked(output, path)?.stdout)
}
