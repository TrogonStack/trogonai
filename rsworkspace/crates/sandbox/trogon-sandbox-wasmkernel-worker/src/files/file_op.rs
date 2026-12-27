use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use trogon_sandbox_contract::{Base64Data, FileOp, FileOpRequest, FileOpResponse, FilePresence};
use trogon_sandbox_file_ops::{EditSpec, FileOpError};
use trogon_sandbox_protocol::unsupported_file_op_response;
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::constants::SHORT_ANSWER_BYTES;
use crate::files::checksum::checksum;
use crate::files::constants::{MKDIR, REMOVE, RENAME};
use crate::files::edit::edit;
use crate::files::file_path::place;
use crate::files::list::{flag, list, stat};
use crate::files::read::read;
use crate::files::script_check::checked;
use crate::files::write::Write;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

pub(crate) async fn file_op(lease: &Lease, request: FileOpRequest) -> FileOpResponse {
    match run(lease, request).await {
        Ok(response) => response,
        Err(error) => error.response(),
    }
}

async fn run(lease: &Lease, request: FileOpRequest) -> Result<FileOpResponse, FileError> {
    let (who, folder) = place(&lease.spec, request.as_user.as_ref())?;
    let at = |path: &str| FilePath::new(folder, path);
    match request.op {
        FileOp::List {
            path,
            recursive,
            max_entries,
        } => list(lease, who, &at(&path)?, recursive, max_entries).await,
        FileOp::Stat { path } => stat(lease, who, &at(&path)?).await,
        FileOp::Read {
            path,
            offset,
            length,
            max_bytes,
        } => read(lease, who, &at(&path)?, offset, length, max_bytes).await,
        FileOp::Checksum { path, offset, length } => checksum(lease, who, &at(&path)?, offset, length).await,
        FileOp::Write {
            path,
            data,
            offset,
            truncate,
            mode,
            create_parents,
        } => {
            let data = decode(&data)?;
            let bytes = data.len() as u64;
            let write = Write {
                offset,
                truncate: truncate.truncates(),
                mode,
                make_folders: create_parents.creates(),
            };
            let size = write.apply(lease, who, &at(&path)?.below_root()?, data).await?;
            Ok(FileOpResponse::Written { bytes, size })
        }
        FileOp::Edit {
            path,
            find,
            replace,
            expected_occurrences,
        } => {
            let spec = EditSpec::new(find, replace, expected_occurrences).map_err(FileOpError::from)?;
            edit(lease, who, &at(&path)?.below_root()?, spec).await
        }
        FileOp::Remove { path, recursive } => {
            let path = at(&path)?.below_root()?;
            let existed = changed(lease, who, REMOVE, &path, flag(recursive.is_recursive())).await?;
            Ok(FileOpResponse::Removed { existed })
        }
        FileOp::Mkdir { path, parents } => {
            let already_existed = changed(lease, who, MKDIR, &at(&path)?, flag(parents.creates())).await?;
            Ok(FileOpResponse::Created { already_existed })
        }
        FileOp::Rename { from, to, overwrite } => {
            let (from, to) = (at(&from)?.below_root()?, at(&to)?.below_root()?);
            let args = [from.absolute(), to.absolute(), flag(overwrite.overwrites())];
            checked(
                lease.script(RENAME, &args, Vec::new(), who, SHORT_ANSWER_BYTES).await?,
                &from,
            )
            .map_err(|error| match error {
                // The script says so of the new path.
                FileError::Failed { kind, message, .. } if message == "already exists" => FileError::Failed {
                    path: to.given().to_owned(),
                    kind,
                    message,
                },
                error => error,
            })?;
            Ok(FileOpResponse::Renamed)
        }
        op @ (FileOp::Search { .. }
        | FileOp::ArchiveGet { .. }
        | FileOp::ArchivePut { .. }
        | FileOp::Checkpoint { .. }
        | FileOp::Changes { .. }
        | FileOp::WatchStart { .. }
        | FileOp::WatchPoll { .. }
        | FileOp::WatchStop { .. }) => Ok(unsupported_file_op_response("wasmkernel", &op)),
    }
}

/// Runs a script that prints 1 when the path was there before it.
async fn changed(
    lease: &Lease,
    who: Who,
    script: &str,
    path: &FilePath,
    flag: &str,
) -> Result<FilePresence, FileError> {
    let output = lease
        .script(script, &[path.absolute(), flag], Vec::new(), who, SHORT_ANSWER_BYTES)
        .await?;
    match checked(output, path)?.stdout.as_slice() {
        b"1\n" => Ok(FilePresence::Present),
        b"0\n" => Ok(FilePresence::Absent),
        _ => Err(FileError::Unreadable),
    }
}

fn decode(data: &Base64Data) -> Result<Vec<u8>, FileError> {
    let bytes = STANDARD
        .decode(data.as_str())
        .map_err(|_| FileOpError::invalid_request("data is not base64"))?;
    if bytes.len() as u64 > FileOp::MAX_WRITE_BYTES {
        let max = FileOp::MAX_WRITE_BYTES;
        return Err(
            FileOpError::too_large(format!("a write takes at most {max} bytes; send the file in parts")).into(),
        );
    }
    Ok(bytes)
}
