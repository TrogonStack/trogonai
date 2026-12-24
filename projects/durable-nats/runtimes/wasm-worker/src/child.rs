use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use durable_nats_sdk::codec;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::wire::Value;

use crate::WasmError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionName(String);

impl FunctionName {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromiseId(String);

impl PromiseId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for PromiseId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonArgs(Vec<serde_json::Value>);

impl JsonArgs {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self(Vec::new()));
        }
        match serde_json::from_slice(bytes) {
            Ok(serde_json::Value::Array(items)) => Ok(Self(items)),
            Ok(_) => Err(WasmError::Trap("child args are not a JSON array".into()).into()),
            Err(e) => Err(WasmError::Trap(format!("child args are not JSON: {e}")).into()),
        }
    }

    pub fn encode(&self) -> Result<Vec<Value>> {
        self.0.iter().map(codec::encode).collect()
    }
}

pub fn result_text(value: &Value) -> Result<String> {
    Ok(codec::decode::<serde_json::Value>(value)?
        .unwrap_or(serde_json::Value::Null)
        .to_string())
}

pub fn rejection_text(stored: &str) -> String {
    BASE64
        .decode(stored)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .map_or_else(|| stored.to_owned(), |json| json.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_args_are_no_args() {
        assert_eq!(JsonArgs::parse(b"").unwrap().encode().unwrap().len(), 0);
        assert_eq!(JsonArgs::parse(b"  ").unwrap().encode().unwrap().len(), 0);
    }

    #[test]
    fn args_must_be_a_json_array() {
        assert!(JsonArgs::parse(b"{}").is_err());
        assert!(JsonArgs::parse(b"[1,").is_err());
        assert_eq!(
            JsonArgs::parse(b"[1,\"a\"]")
                .unwrap()
                .encode()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn a_codec_rejection_reads_back_as_json_and_plain_text_stays() {
        let encoded = codec::encode(&"no").unwrap().data.unwrap();
        assert_eq!(rejection_text(&encoded), "\"no\"");
        assert_eq!(rejection_text("boom"), "boom");
    }
}
