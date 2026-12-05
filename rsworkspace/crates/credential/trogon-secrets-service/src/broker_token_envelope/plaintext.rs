//! The ADR 0095 token-set JSON object, encoded only inside the sealed
//! envelope. Token strings are held in zeroizing buffers while the JSON is
//! built or parsed.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use buffa_types::google::protobuf::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use trogon_std::SecretString;
use trogonai_proto::connections::types::v1alpha1::{AccessExpiry, access_expiry::Evidence};
use zeroize::Zeroizing;

use crate::broker_material::{OpenedTokenSet, TokenSetPlaintext, TokenSetSealBinding};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlaintextError {
    Malformed,
    Integrity,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenSetJson {
    #[serde(serialize_with = "serialize_secret", deserialize_with = "deserialize_secret")]
    access_token: Zeroizing<String>,
    #[serde(
        serialize_with = "serialize_optional_secret",
        deserialize_with = "deserialize_optional_secret"
    )]
    refresh_token: Option<Zeroizing<String>>,
    token_type: String,
    access_expiry: AccessExpiryJson,
    refresh_token_expires_at: Option<TimestampJson>,
    granted_scope: Option<Vec<String>>,
    issuer: String,
    resource: Option<String>,
    bundle_generation: u64,
    operation_id: String,
    fence: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum AccessExpiryJson {
    Reported { seconds: u64, nanos: u32 },
    Documented { seconds: u64, nanos: u32 },
    Unknown,
    NonExpiring,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimestampJson {
    seconds: u64,
    nanos: u32,
}

impl std::fmt::Debug for TokenSetJson {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenSetJson")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "[REDACTED]"))
            .field("token_type", &self.token_type)
            .field("access_expiry", &self.access_expiry)
            .field("refresh_token_expires_at", &self.refresh_token_expires_at)
            .field("granted_scope", &self.granted_scope)
            .field("issuer", &self.issuer)
            .field("resource", &self.resource)
            .field("bundle_generation", &self.bundle_generation)
            .field("operation_id", &self.operation_id)
            .field("fence", &self.fence)
            .finish()
    }
}

pub(crate) fn encode_plaintext(plaintext: &TokenSetPlaintext) -> Result<Zeroizing<Vec<u8>>, PlaintextError> {
    if plaintext.token_type.is_empty()
        || plaintext.issuer.is_empty()
        || plaintext.operation_id.is_empty()
        || plaintext.fence == 0
        || plaintext.bundle_generation == 0
        || plaintext.resource.as_ref().is_some_and(String::is_empty)
        || plaintext
            .granted_scope
            .as_ref()
            .is_some_and(|scopes| scopes.iter().any(String::is_empty))
    {
        return Err(PlaintextError::Malformed);
    }
    let json = TokenSetJson {
        access_token: Zeroizing::new(plaintext.access_token.as_str().to_owned()),
        refresh_token: plaintext
            .refresh_token
            .as_ref()
            .map(|token| Zeroizing::new(token.as_str().to_owned())),
        token_type: plaintext.token_type.clone(),
        access_expiry: expiry_to_json(&plaintext.access_expiry)?,
        refresh_token_expires_at: plaintext
            .refresh_token_expires_at
            .map(system_time_to_json)
            .transpose()?,
        granted_scope: plaintext.granted_scope.clone(),
        issuer: plaintext.issuer.clone(),
        resource: plaintext.resource.clone(),
        bundle_generation: plaintext.bundle_generation,
        operation_id: plaintext.operation_id.clone(),
        fence: plaintext.fence,
    };
    serde_json::to_vec(&json)
        .map(Zeroizing::new)
        .map_err(|_| PlaintextError::Malformed)
}

pub(crate) fn decode_plaintext(bytes: &[u8], binding: &TokenSetSealBinding) -> Result<OpenedTokenSet, PlaintextError> {
    let json: TokenSetJson = serde_json::from_slice(bytes).map_err(|_| PlaintextError::Malformed)?;
    if json.bundle_generation != binding.bundle_generation {
        return Err(PlaintextError::Integrity);
    }
    if json.token_type.is_empty()
        || json.issuer.is_empty()
        || json.operation_id.is_empty()
        || json.fence == 0
        || json.bundle_generation == 0
        || json.resource.as_ref().is_some_and(String::is_empty)
        || json
            .granted_scope
            .as_ref()
            .is_some_and(|scopes| scopes.iter().any(String::is_empty))
    {
        return Err(PlaintextError::Malformed);
    }
    let access_token = SecretString::new(json.access_token.as_str()).map_err(|_| PlaintextError::Malformed)?;
    let refresh_token = json
        .refresh_token
        .as_ref()
        .map(|token| SecretString::new(token.as_str()).map_err(|_| PlaintextError::Malformed))
        .transpose()?;
    Ok(OpenedTokenSet {
        access_token,
        refresh_token,
        access_expiry: expiry_from_json(json.access_expiry)?,
        refresh_token_expires_at: json.refresh_token_expires_at.map(system_time_from_json).transpose()?,
        granted_scope: json.granted_scope,
        bundle_generation: json.bundle_generation,
        operation_id: json.operation_id,
        fence: json.fence,
    })
}

fn expiry_to_json(expiry: &AccessExpiry) -> Result<AccessExpiryJson, PlaintextError> {
    match expiry.evidence.as_ref() {
        Some(Evidence::ReportedExpiresAt(at)) => Ok(AccessExpiryJson::Reported {
            seconds: u64::try_from(at.seconds).map_err(|_| PlaintextError::Malformed)?,
            nanos: u32::try_from(at.nanos).map_err(|_| PlaintextError::Malformed)?,
        }),
        Some(Evidence::DocumentedExpiresAt(at)) => Ok(AccessExpiryJson::Documented {
            seconds: u64::try_from(at.seconds).map_err(|_| PlaintextError::Malformed)?,
            nanos: u32::try_from(at.nanos).map_err(|_| PlaintextError::Malformed)?,
        }),
        Some(Evidence::Unknown(_)) => Ok(AccessExpiryJson::Unknown),
        Some(Evidence::NonExpiring(_)) => Ok(AccessExpiryJson::NonExpiring),
        None => Err(PlaintextError::Malformed),
    }
}

fn expiry_from_json(json: AccessExpiryJson) -> Result<AccessExpiry, PlaintextError> {
    let evidence = match json {
        AccessExpiryJson::Reported { seconds, nanos } => {
            Evidence::ReportedExpiresAt(Box::new(timestamp(seconds, nanos)?))
        }
        AccessExpiryJson::Documented { seconds, nanos } => {
            Evidence::DocumentedExpiresAt(Box::new(timestamp(seconds, nanos)?))
        }
        AccessExpiryJson::Unknown => Evidence::Unknown(Box::default()),
        AccessExpiryJson::NonExpiring => Evidence::NonExpiring(Box::default()),
    };
    Ok(AccessExpiry {
        evidence: Some(evidence),
    })
}

fn timestamp(seconds: u64, nanos: u32) -> Result<Timestamp, PlaintextError> {
    if nanos >= 1_000_000_000 {
        return Err(PlaintextError::Malformed);
    }
    Ok(Timestamp {
        seconds: i64::try_from(seconds).map_err(|_| PlaintextError::Malformed)?,
        nanos: i32::try_from(nanos).map_err(|_| PlaintextError::Malformed)?,
        ..Default::default()
    })
}

fn system_time_to_json(time: SystemTime) -> Result<TimestampJson, PlaintextError> {
    let duration = time.duration_since(UNIX_EPOCH).map_err(|_| PlaintextError::Malformed)?;
    Ok(TimestampJson {
        seconds: duration.as_secs(),
        nanos: duration.subsec_nanos(),
    })
}

fn system_time_from_json(json: TimestampJson) -> Result<SystemTime, PlaintextError> {
    if json.nanos >= 1_000_000_000 {
        return Err(PlaintextError::Malformed);
    }
    UNIX_EPOCH
        .checked_add(Duration::new(json.seconds, json.nanos))
        .ok_or(PlaintextError::Malformed)
}

fn serialize_secret<S>(value: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(value.as_str())
}

fn deserialize_secret<'de, D>(deserializer: D) -> Result<Zeroizing<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).map(Zeroizing::new)
}

fn serialize_optional_secret<S>(value: &Option<Zeroizing<String>>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(secret) => serializer.serialize_some(secret.as_str()),
        None => serializer.serialize_none(),
    }
}

fn deserialize_optional_secret<'de, D>(deserializer: D) -> Result<Option<Zeroizing<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.map(Zeroizing::new))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(generation: u64) -> TokenSetSealBinding {
        TokenSetSealBinding {
            tenant_id: trogonai_proto::hierarchy::v1alpha1::NodeId {
                value: "tenant-node".to_owned(),
            },
            secret_ref: trogonai_proto::secrets::v1alpha1::SecretRef { id: "a".repeat(43) },
            purpose: trogonai_proto::secrets::credentials::v1alpha1::CredentialPurpose::Live,
            bundle_generation: generation,
        }
    }

    fn plaintext(generation: u64) -> TokenSetPlaintext {
        TokenSetPlaintext {
            access_token: SecretString::new("access-token").expect("access"),
            refresh_token: Some(SecretString::new("refresh-token").expect("refresh")),
            token_type: "Bearer".to_owned(),
            access_expiry: AccessExpiry {
                evidence: Some(Evidence::ReportedExpiresAt(Box::new(Timestamp {
                    seconds: 2_000,
                    nanos: 0,
                    ..Default::default()
                }))),
            },
            refresh_token_expires_at: Some(UNIX_EPOCH + Duration::from_secs(3_000)),
            granted_scope: Some(vec!["read".to_owned()]),
            issuer: "https://issuer.example".to_owned(),
            resource: Some("https://mcp.example".to_owned()),
            bundle_generation: generation,
            operation_id: "op-1".to_owned(),
            fence: 1,
        }
    }

    #[test]
    fn plaintext_round_trips_through_json() {
        let encoded = encode_plaintext(&plaintext(1)).expect("encode");
        let opened = decode_plaintext(&encoded, &binding(1)).expect("decode");
        assert_eq!(opened.access_token.as_str(), "access-token");
        assert_eq!(
            opened.refresh_token.as_ref().map(SecretString::as_str),
            Some("refresh-token")
        );
        assert_eq!(opened.bundle_generation, 1);
        assert_eq!(opened.operation_id, "op-1");
        assert_eq!(opened.fence, 1);
    }

    #[test]
    fn plaintext_refuses_a_different_bundle_generation() {
        let encoded = encode_plaintext(&plaintext(1)).expect("encode");
        assert_eq!(
            decode_plaintext(&encoded, &binding(2)).expect_err("generation mismatch"),
            PlaintextError::Integrity
        );
    }

    #[test]
    fn plaintext_json_does_not_expose_tokens_in_debug_output() {
        let encoded = encode_plaintext(&plaintext(1)).expect("encode");
        let json: TokenSetJson = serde_json::from_slice(&encoded).expect("json");
        let debug = format!("{json:?}");
        assert!(!debug.contains("access-token"));
        assert!(!debug.contains("refresh-token"));
    }
}
