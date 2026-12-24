use std::path::PathBuf;

use super::constants::KEY_LEN;

#[derive(Debug, thiserror::Error)]
pub enum CheckpointKeyError {
    #[error("could not read checkpoint key {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("checkpoint key {path} must hold {KEY_LEN} bytes as hex, for example from `openssl rand -hex 32`")]
    Format { path: PathBuf },
    #[error("requiring encrypted checkpoints needs a key to encrypt new ones; set --checkpoint-key-file")]
    RequiredWithoutKey,
}
