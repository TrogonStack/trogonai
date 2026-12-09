use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(pub String);

impl Cursor {
    pub fn from_position(board: &str, position: trogon_decider_runtime::StreamPosition) -> Self {
        Self::at(board, position.as_u64())
    }

    pub(crate) fn at(board: &str, seq: u64) -> Self {
        Self(URL_SAFE_NO_PAD.encode(format!("1:{board}:{seq}")))
    }

    pub(crate) fn next_sequence(&self, board: &str) -> Result<u64> {
        let sequence = self.position(board)?;
        ensure!(sequence > 0, crate::InvalidRequest("invalid cursor sequence"));
        sequence
            .checked_add(1)
            .ok_or_else(|| crate::InvalidRequest("cursor past end of sequence space").into())
    }

    /// The board stream position the cursor names, which is zero before the first event.
    pub(crate) fn position(&self, board: &str) -> Result<u64> {
        let bytes = URL_SAFE_NO_PAD
            .decode(&self.0)
            .map_err(|_| crate::InvalidRequest("invalid board cursor"))?;
        let value = std::str::from_utf8(&bytes).map_err(|_| crate::InvalidRequest("invalid board cursor"))?;
        let number = value
            .strip_prefix(&format!("1:{board}:"))
            .ok_or(crate::InvalidRequest("cursor does not belong to this board"))?;
        let sequence = number
            .parse::<u64>()
            .map_err(|_| crate::InvalidRequest("invalid cursor sequence"))?;
        ensure!(
            number == sequence.to_string(),
            crate::InvalidRequest("invalid cursor sequence")
        );
        Ok(sequence)
    }
}
