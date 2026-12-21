use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use trogon_sandbox_contract::{Base64Data, FileOp, FileOpErrorKind as Kind, FileOpResponse as Reply, FileSha256};

use super::{Guest, failed, io};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Frame<'a> {
    Entry { size: u64 },
    Bytes(&'a str),
    End { sent: u64 },
}

pub(super) struct Range {
    pub(super) data: Vec<u8>,
    pub(super) total_size: u64,
    pub(super) truncated: bool,
}

impl Range {
    fn parse(output: &[u8], offset: u64, requested: Option<u64>, limit: u64) -> Result<Self, Reply> {
        let mut frames = serde_json::Deserializer::from_slice(output).into_iter::<Frame<'_>>();
        let Some(Ok(Frame::Entry { size })) = frames.next() else {
            return Err(io());
        };
        let available = size.saturating_sub(offset);
        let wanted = requested.map_or(available, |n| n.min(available));
        let expected = wanted.min(limit);
        let mut data = Vec::new();
        while let Some(frame) = frames.next() {
            match frame.map_err(|_| io())? {
                Frame::Bytes(chunk) => {
                    STANDARD.decode_vec(chunk, &mut data).map_err(|_| io())?;
                    if data.len() as u64 > expected {
                        return Err(io());
                    }
                }
                Frame::End { sent } if sent == expected && sent == data.len() as u64 && frames.next().is_none() => {
                    return Ok(Self {
                        data,
                        total_size: size,
                        truncated: wanted > limit,
                    });
                }
                _ => return Err(io()),
            }
        }
        Err(io())
    }

    pub(super) fn content(self, offset: u64) -> Result<Reply, Reply> {
        let eof = self.total_size.saturating_sub(offset) <= self.data.len() as u64;
        Ok(Reply::Content {
            data: Base64Data::new(STANDARD.encode(self.data)).map_err(|_| io())?,
            offset,
            total_size: self.total_size,
            eof: eof.into(),
            truncated: self.truncated.into(),
        })
    }

    pub(super) fn whole(self) -> Result<Vec<u8>, Reply> {
        if self.truncated {
            return Err(failed(Kind::TooLarge, "Virtax file range exceeds 16 MiB"));
        }
        Ok(self.data)
    }

    pub(super) fn checksum(self) -> Result<Reply, Reply> {
        let total_size = self.total_size;
        let data = self.whole()?;
        Ok(Reply::Checksum {
            sha256: FileSha256::new(
                Sha256::digest(&data)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>(),
            )
            .map_err(|_| io())?,
            bytes: data.len() as u64,
            total_size,
        })
    }
}

impl Guest<'_> {
    pub(super) async fn read(
        &self,
        path: &str,
        offset: u64,
        length: Option<u64>,
        max_bytes: Option<u64>,
    ) -> Result<Range, Reply> {
        let limit = max_bytes.unwrap_or(FileOp::MAX_READ_BYTES).min(FileOp::MAX_READ_BYTES);
        let count = length.unwrap_or(limit).min(limit);
        let flags = ["--offset", &offset.to_string(), "--length", &count.to_string()];
        let output = self.request("read", &flags, path, None, None).await?;
        Range::parse(&output, offset, length, limit)
    }
}
