mod metadata;
mod read;
mod transport;

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use tokio::time::timeout;
use trogon_sandbox_contract::{
    FileKind, FileOp, FileOpErrorKind as Kind, FileOpRequest, FileOpResponse as Reply, LeaseError, LeaseId,
    ReadFileRequest, ReadFileResponse, WriteFilesRequest, WriteFilesResponse,
};
use trogon_sandbox_protocol::{VerbScope, unsupported_file_op_response};

use self::metadata::Entry;
use super::{Refusal, decode, encode};
use crate::provider::Provider;
use crate::vx::Vx;

struct Guest<'a> {
    api: &'a Vx,
    machine: &'a str,
}

fn failed(kind: Kind, message: &str) -> Reply {
    Reply::Failed {
        kind,
        message: message.to_owned(),
    }
}

fn io() -> Reply {
    failed(Kind::Io, "Virtax did not confirm the file operation")
}

fn denial(response: Reply) -> LeaseError {
    match response {
        Reply::Failed { message, .. } => LeaseError::Backend { message },
        _ => LeaseError::Backend {
            message: "Virtax file operation failed".to_owned(),
        },
    }
}

fn identity() -> LeaseError {
    LeaseError::InvalidSpec {
        reason: "Virtax file operations run as the configured machine user".to_owned(),
    }
}

pub(super) async fn handle(
    provider: &Provider,
    lease: &LeaseId,
    scope: &VerbScope,
    verb: &str,
    payload: &[u8],
) -> serde_json::Result<Bytes> {
    let machine = match provider.machine_for(lease, scope).await {
        Ok(machine) => machine,
        Err(error) => return encode(&Refusal::Denied(error.denial(lease))),
    };
    let guest = Guest {
        api: &provider.api,
        machine: &machine,
    };
    match timeout(Duration::from_secs(60), guest.serve(verb, payload)).await {
        Ok(response) => response,
        Err(_) => encode(&Refusal::Denied(LeaseError::Backend {
            message: "Virtax file operation exceeded its deadline".to_owned(),
        })),
    }
}

impl Guest<'_> {
    async fn serve(&self, verb: &str, payload: &[u8]) -> serde_json::Result<Bytes> {
        match verb {
            "read_file" => {
                let request: ReadFileRequest = decode(payload)?;
                if request.as_user.is_some() {
                    return encode(&ReadFileResponse::Denied(identity()));
                }
                let response = match self
                    .read(&request.path, 0, None, None)
                    .await
                    .and_then(read::Range::whole)
                {
                    Ok(data) => ReadFileResponse::Content { data },
                    Err(Reply::NotFound { .. }) => ReadFileResponse::NotFound,
                    Err(error) => ReadFileResponse::Denied(denial(error)),
                };
                encode(&response)
            }
            "write_files" => {
                let request: WriteFilesRequest = decode(payload)?;
                if request.as_user.is_some() {
                    return encode(&WriteFilesResponse::Denied(identity()));
                }
                for file in request.files {
                    if let Err(error) = self.write(&file.path, &file.content, file.mode).await {
                        return encode(&WriteFilesResponse::Denied(denial(error)));
                    }
                }
                encode(&WriteFilesResponse::Written)
            }
            _ => {
                let request: FileOpRequest = decode(payload)?;
                if request.as_user.is_some() {
                    return encode(&Reply::Unsupported {
                        message: identity().to_string(),
                    });
                }
                let reply = match self.perform(request.op).await {
                    Ok(reply) | Err(reply) => reply,
                };
                encode(&reply)
            }
        }
    }

    async fn perform(&self, op: FileOp) -> Result<Reply, Reply> {
        match op {
            FileOp::Stat { path } => Ok(Reply::Stat {
                stat: self.stat(&path).await?,
            }),
            FileOp::List {
                path,
                recursive,
                max_entries,
            } => self.list(&path, recursive.is_recursive(), max_entries).await,
            FileOp::Read {
                path,
                offset,
                length,
                max_bytes,
            } => self.read(&path, offset, length, max_bytes).await?.content(offset),
            FileOp::Checksum { path, offset, length } => self.read(&path, offset, length, None).await?.checksum(),
            FileOp::Write {
                path,
                offset: 0,
                data,
                truncate,
                mode,
                create_parents,
            } if truncate.truncates() && create_parents.creates() => {
                let bytes = STANDARD.decode(data.as_str()).map_err(|_| io())?;
                self.write(&path, &bytes, mode).await
            }
            FileOp::Write { .. } => Err(Reply::Unsupported {
                message: "Virtax writes require offset=0, truncate=true and create_parents=true".to_owned(),
            }),
            FileOp::Mkdir { parents, .. } if !parents.creates() => Err(Reply::Unsupported {
                message: "Virtax mkdir requires parents=true".to_owned(),
            }),
            FileOp::Mkdir { path, .. } => self.mkdir(&path).await,
            FileOp::Rename { from, to, overwrite } => {
                let flags: &[&str] = if overwrite.overwrites() { &[] } else { &["--keep"] };
                let bytes = self.request("rename", flags, &from, Some(&to), None).await?;
                Entry::parse(&bytes)?;
                Ok(Reply::Renamed)
            }
            FileOp::Remove { path, recursive } => {
                let flags: &[&str] = if recursive.is_recursive() {
                    &["--recursive"]
                } else {
                    &[]
                };
                let existed = match self.request("remove", flags, &path, None, None).await {
                    Ok(bytes) => {
                        #[derive(serde::Deserialize)]
                        struct Removed {
                            removed: String,
                        }
                        let reply: Removed = serde_json::from_slice(&bytes).map_err(|_| io())?;
                        if STANDARD.decode(reply.removed).map_err(|_| io())?.is_empty() {
                            return Err(io());
                        }
                        true
                    }
                    Err(Reply::NotFound { .. }) => false,
                    Err(error) => return Err(error),
                };
                Ok(Reply::Removed {
                    existed: existed.into(),
                })
            }
            _ => Err(unsupported_file_op_response("virtax", &op)),
        }
    }

    async fn write(&self, path: &str, data: &[u8], mode: Option<u32>) -> Result<Reply, Reply> {
        if data.len() as u64 > FileOp::MAX_WRITE_BYTES {
            return Err(failed(Kind::TooLarge, "Virtax writes are limited to 16 MiB"));
        }
        if mode.is_some_and(|mode| mode > 0o7777) {
            return Err(failed(Kind::InvalidRequest, "invalid Unix permission bits"));
        }
        let mode = mode.map(|mode| format!("{mode:o}"));
        let flags = mode.as_deref().map(|mode| ["--mode", mode]);
        let output = self
            .request(
                "write",
                flags.as_ref().map_or(&[], |v| v.as_slice()),
                path,
                None,
                Some(data),
            )
            .await?;
        let entry = Entry::parse(&output)?;
        if entry.kind != FileKind::File || entry.size != data.len() as u64 {
            return Err(io());
        }
        Ok(Reply::Written {
            bytes: entry.size,
            size: entry.size,
        })
    }

    async fn mkdir(&self, path: &str) -> Result<Reply, Reply> {
        let existed = match self.stat(path).await {
            Ok(stat) if stat.kind == FileKind::Directory => true,
            Ok(_) => return Err(failed(Kind::AlreadyExists, "a non-directory exists at this path")),
            Err(Reply::NotFound { .. }) => {
                let entry = Entry::parse(&self.request("mkdir", &[], path, None, None).await?)?;
                if entry.kind != FileKind::Directory {
                    return Err(io());
                }
                false
            }
            Err(error) => return Err(error),
        };
        Ok(Reply::Created {
            already_existed: existed.into(),
        })
    }
}

#[cfg(all(test, unix))]
mod tests;
