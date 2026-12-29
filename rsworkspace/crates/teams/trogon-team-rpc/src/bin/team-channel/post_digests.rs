//! Offline digests for a channel post registration. Never connects.

use buffa::Message as _;
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use trogonai_proto::teams::PostToChannelRequest;

use super::constants::POST_TO_CHANNEL;

/// SHA-256 digests of the fixed operation name and encoded post arguments.
pub(super) fn report(request: &PostToChannelRequest) -> Value {
    Value::Object(Map::from_iter([
        ("operation_name".into(), POST_TO_CHANNEL.into()),
        ("operation_digest".into(), digest_hex(POST_TO_CHANNEL.as_bytes()).into()),
        ("arguments_digest".into(), digest_hex(&request.encode_to_vec()).into()),
    ]))
}

fn digest_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests;
