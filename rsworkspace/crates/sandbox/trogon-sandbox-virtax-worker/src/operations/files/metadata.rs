use std::collections::VecDeque;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use serde::Deserialize;
use trogon_sandbox_contract::{FileKind, FileOp, FileOpErrorKind as Kind, FileOpResponse as Reply, FileStat};

use super::{Guest, failed, io};

#[derive(Deserialize)]
pub(super) struct Entry {
    name: String,
    #[serde(rename = "type")]
    pub(super) kind: FileKind,
    pub(super) size: u64,
    mode: u32,
    modified: Option<String>,
    symlink: Option<String>,
}

#[derive(Deserialize)]
struct Listing {
    entries: Vec<Entry>,
}

fn decode_path(path: &str) -> Result<String, Reply> {
    let bytes = STANDARD.decode(path).map_err(|_| io())?;
    String::from_utf8(bytes).map_err(|_| failed(Kind::InvalidPath, "Virtax guest path is not UTF-8"))
}

impl Entry {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, Reply> {
        serde_json::from_slice(bytes).map_err(|_| io())
    }

    fn stat(self, path: String) -> Result<FileStat, Reply> {
        Ok(FileStat {
            path,
            name: decode_path(&self.name)?,
            kind: self.kind,
            size: self.size,
            mode: Some(self.mode & 0o7777),
            modified_unix_ms: self
                .modified
                .as_deref()
                .map(DateTime::parse_from_rfc3339)
                .transpose()
                .map_err(|_| io())?
                .map(|time| time.timestamp_millis()),
            symlink_target: self.symlink.as_deref().map(decode_path).transpose()?,
        })
    }
}

impl Guest<'_> {
    pub(super) async fn stat(&self, path: &str) -> Result<FileStat, Reply> {
        Entry::parse(&self.request("stat", &[], path, None, None).await?)?.stat(path.to_owned())
    }

    pub(super) async fn list(&self, path: &str, recursive: bool, max: Option<u32>) -> Result<Reply, Reply> {
        let limit = max.unwrap_or(FileOp::DEFAULT_MAX_ENTRIES).min(FileOp::MAX_ENTRIES) as usize;
        let mut entries = Vec::new();
        let mut pending = VecDeque::from([String::new()]);
        while let Some(relative) = pending.pop_front() {
            let directory = if relative.is_empty() {
                path.to_owned()
            } else {
                format!("{}/{relative}", path.trim_end_matches('/'))
            };
            let output = self.request("list", &[], &directory, None, None).await?;
            let listing: Listing = serde_json::from_slice(&output).map_err(|_| io())?;
            for entry in listing.entries {
                if entries.len() == limit {
                    return Ok(Reply::Listing {
                        entries,
                        truncated: true.into(),
                    });
                }
                let mut stat = entry.stat(String::new())?;
                if matches!(stat.name.as_str(), "" | "." | "..") || stat.name.contains(['/', '\0']) {
                    return Err(io());
                }
                stat.path = if relative.is_empty() {
                    stat.name.clone()
                } else {
                    format!("{relative}/{}", stat.name)
                };
                if recursive && stat.kind == FileKind::Directory {
                    pending.push_back(stat.path.clone());
                }
                entries.push(stat);
            }
        }
        Ok(Reply::Listing {
            entries,
            truncated: false.into(),
        })
    }
}
