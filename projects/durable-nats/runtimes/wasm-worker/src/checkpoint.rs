use base64::{engine::general_purpose::STANDARD, Engine};
use durable_nats_sdk::error::Result;
use serde::{Deserialize, Serialize};

use crate::WasmError;

/// The journal stores the encoded state in both the marker's param and its
/// value, about four times the raw size in one record. This keeps that record
/// well under the broker's default 1 MiB payload limit. It is not configurable
/// because a lower limit would strand runs that already saved a larger state.
pub const MAX_CHECKPOINT_BYTES: usize = 64 * 1024;

const FORMAT: u64 = 1;

/// Application state in the envelope the journal stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ByteCheckpoint {
    schema_version: u32,
    data: Vec<u8>,
}

// Replay compares a digest of the encoded bytes. Keep the fields sorted so the
// order is the same with and without serde_json/preserve_order.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    data: String,
    format: u64,
    schema: u32,
}

impl ByteCheckpoint {
    pub fn new(schema_version: u32, data: Vec<u8>) -> Result<Self> {
        if data.len() > MAX_CHECKPOINT_BYTES {
            return Err(WasmError::CheckpointTooLarge {
                cap: MAX_CHECKPOINT_BYTES,
                size: data.len(),
            }
            .into());
        }
        Ok(Self {
            schema_version,
            data,
        })
    }

    pub fn into_parts(self) -> (u32, Vec<u8>) {
        (self.schema_version, self.data)
    }

    pub fn encode(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(Envelope {
            data: STANDARD.encode(&self.data),
            format: FORMAT,
            schema: self.schema_version,
        })?)
    }

    pub fn decode(stored: serde_json::Value) -> Result<Self> {
        // Read the format alone first. Another format may use other fields.
        match stored.get("format").and_then(serde_json::Value::as_u64) {
            Some(FORMAT) => {}
            Some(found) => return Err(WasmError::UnknownCheckpointFormat { found }.into()),
            None => return Err(WasmError::NotAByteCheckpoint.into()),
        }
        let envelope: Envelope =
            serde_json::from_value(stored).map_err(|_| WasmError::NotAByteCheckpoint)?;
        let data = STANDARD
            .decode(envelope.data)
            .map_err(|_| WasmError::NotAByteCheckpoint)?;
        Self::new(envelope.schema, data)
    }
}

#[cfg(test)]
mod tests {
    use durable_nats_sdk::error::ClientError;
    use serde_json::json;

    use super::*;

    #[test]
    fn the_stored_format_is_stable() {
        let state = ByteCheckpoint::new(7, vec![0, 255, 16]).unwrap();
        let stored = state.encode().unwrap();
        assert_eq!(
            serde_json::to_string(&stored).unwrap(),
            r#"{"data":"AP8Q","format":1,"schema":7}"#
        );
        assert_eq!(ByteCheckpoint::decode(stored).unwrap(), state);
    }

    #[test]
    fn state_at_the_cap_round_trips_and_one_more_byte_is_refused() {
        let state = ByteCheckpoint::new(1, vec![0xff; MAX_CHECKPOINT_BYTES]).unwrap();
        assert_eq!(
            ByteCheckpoint::decode(state.encode().unwrap()).unwrap(),
            state
        );
        assert!(matches!(
            ByteCheckpoint::new(1, vec![0; MAX_CHECKPOINT_BYTES + 1]),
            Err(ClientError::Terminal(_))
        ));
        let stored = json!({
            "data": STANDARD.encode(vec![0; MAX_CHECKPOINT_BYTES + 1]), "format": 1, "schema": 1
        });
        assert!(matches!(
            ByteCheckpoint::decode(stored),
            Err(ClientError::Terminal(_))
        ));
    }

    #[test]
    fn an_unknown_format_waits_for_another_worker_and_other_values_are_terminal() {
        assert!(matches!(
            ByteCheckpoint::decode(json!({"format": 2, "blob": "elsewhere"})),
            Err(ClientError::Transient(_))
        ));
        for stored in [
            json!(21),
            json!({"format": 1, "data": "AA==", "schema": -1}),
            json!({"format": 1, "data": "not base64", "schema": 1}),
        ] {
            assert!(matches!(
                ByteCheckpoint::decode(stored),
                Err(ClientError::Terminal(_))
            ));
        }
    }
}
