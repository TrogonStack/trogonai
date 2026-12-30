//! The loader relays an opaque blob and its independently retained receipt.
//! A digest detects accidental substitution. This assumes trusted storage.
use anyhow::{Result, ensure};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub plan: String,
    pub app: String,
    pub change: String,
    pub state: String,
}

impl Checkpoint {
    pub fn pack(&self) -> Result<String> {
        let mut compressor = ZlibEncoder::new(Vec::new(), Compression::fast());
        compressor.write_all(&serde_json::to_vec(self)?)?;
        Ok(hex::encode(compressor.finish()?))
    }

    pub fn digest(blob: &str) -> String {
        hex::encode(Sha256::digest(blob.as_bytes()))
    }

    pub fn unpack(blob: &str, digest: &str) -> Result<Self> {
        ensure!(Self::digest(blob) == digest, "checkpoint digest mismatch");
        let compressed = hex::decode(blob)?;
        let mut decoder = ZlibDecoder::new(compressed.as_slice());
        let mut bytes = Vec::new();
        decoder.by_ref().take(1_000_001).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 1_000_000 && decoder.total_in() == compressed.len() as u64,
            "invalid checkpoint size"
        );
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[test]
fn checkpoint_rejects_unpinned_changes() -> Result<()> {
    let checkpoint = Checkpoint {
        plan: "p".into(),
        app: "a".into(),
        change: "c".into(),
        state: "s".into(),
    };
    let blob = checkpoint.pack()?;
    let digest = Checkpoint::digest(&blob);
    assert_eq!(Checkpoint::unpack(&blob, &digest)?.state, "s");
    assert!(Checkpoint::unpack(&format!("{blob}00"), &digest).is_err());
    Ok(())
}
