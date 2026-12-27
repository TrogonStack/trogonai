use trogon_sandbox_contract::{FileOp, FileOpResponse};
use trogon_sandbox_file_ops::{EditOutcome, EditSpec, FileOpError};
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::files::constants::REPLACE;
use crate::files::read::read_range;
use crate::files::script_check::checked;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

/// Replaces text in a file. The new content takes the file's place in one step, but a program in the guest that writes
/// the file between the read and that step loses what it wrote.
pub(super) async fn edit(
    lease: &Lease,
    who: Who,
    path: &FilePath,
    spec: EditSpec,
) -> Result<FileOpResponse, FileError> {
    let max = FileOp::MAX_READ_BYTES;
    let range = read_range(lease, who, path, 0, None, max).await?;
    if range.file_bytes > max {
        return Err(FileOpError::too_large(format!("{} is over the {max} bytes an edit takes", path.given())).into());
    }
    let (content, occurrences) = match spec.apply(&range.rest)? {
        EditOutcome::Rejected { occurrences } => {
            return Ok(FileOpResponse::EditRejected {
                occurrences,
                expected: spec.expected_occurrences().get(),
            });
        }
        EditOutcome::Replaced { content, occurrences } => (content, occurrences),
    };
    let size = content.len() as u64;
    if size > max {
        return Err(FileOpError::too_large(format!("{} would grow past {max} bytes", path.given())).into());
    }
    checked(lease.script(REPLACE, &[path.absolute()], content, who, 0).await?, path)?;
    Ok(FileOpResponse::Edited { occurrences, size })
}
