//! Runtime registration supplies bytes, never authority to approve a new pin.
use std::sync::LazyLock;

use super::{BASE64_STANDARD, ResponsePolicy, ResponsePolicyError, ResponsePolicyRef};
use base64::Engine as _;

pub(super) const MAX_JSON_DEPTH: usize = 32;
pub(super) const VERSION: u32 = 1;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    required_host: &'static str,
    policy_id: &'static str,
    #[serde(deserialize_with = "decode_digest")]
    sha256: [u8; 32],
    request_path: &'static str,
    response_media_types: Vec<&'static str>,
    max_json_depth: usize,
}

pub(super) struct Registry {
    entries: Vec<Entry>,
}

impl Registry {
    fn load(json: &'static str) -> Result<Self, ResponsePolicyError> {
        let entries: Vec<Entry> = serde_json::from_str(json).map_err(|_| ResponsePolicyError::InvalidPolicyDocument)?;
        Self::new(entries)
    }

    fn new(entries: Vec<Entry>) -> Result<Self, ResponsePolicyError> {
        if entries.is_empty() {
            return Err(ResponsePolicyError::InvalidPolicyDocument);
        }
        for (index, entry) in entries.iter().enumerate() {
            if super::super::http_transport::validate_dns_name(entry.required_host).is_err()
                || entry.policy_id.is_empty()
                || !entry.request_path.starts_with('/')
                || entry.request_path.contains(['?', '#'])
                || entry.response_media_types.is_empty()
                || !entry
                    .response_media_types
                    .iter()
                    .all(|media| matches!(*media, "application/json" | "application/graphql-response+json"))
                || !(1..=MAX_JSON_DEPTH).contains(&entry.max_json_depth)
                || entries[..index]
                    .iter()
                    .any(|previous| previous.policy_id == entry.policy_id || previous.sha256 == entry.sha256)
            {
                return Err(ResponsePolicyError::InvalidPolicyDocument);
            }
        }
        Ok(Self { entries })
    }
}

fn decode_digest<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
    let encoded: &str = serde::Deserialize::deserialize(deserializer)?;
    BASE64_STANDARD
        .decode(encoded)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| serde::de::Error::custom("invalid reviewed SHA-256 digest"))
}

impl Entry {
    fn policy(&'static self) -> ResponsePolicy {
        ResponsePolicy {
            policy_id: self.policy_id,
            digest: self.sha256,
            request_media_type: "application/json",
            request_method: "POST",
            request_path: self.request_path,
            response_media_types: &self.response_media_types,
            max_json_depth: self.max_json_depth,
            body_sensitive_authorization: false,
            credential_scan: &super::CredentialScanForm::ALL,
        }
    }
}

static REGISTRY: LazyLock<Result<Registry, ResponsePolicyError>> =
    LazyLock::new(|| Registry::load(include_str!("reviewed.json")));

pub(super) fn reviewed() -> Result<&'static Registry, ResponsePolicyError> {
    REGISTRY.as_ref().map_err(|error| *error)
}

impl Registry {
    // Unlisted hosts retain the existing optional policy behavior. Multiple
    // reviewed releases may coexist for the same host during rollout.
    pub(super) fn validate_host(&self, host: &str, policy: Option<&ResponsePolicy>) -> Result<(), ResponsePolicyError> {
        let host = host.trim_end_matches('.');
        let mut required = false;
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.required_host.eq_ignore_ascii_case(host))
        {
            required = true;
            if policy.is_some_and(|policy| policy.policy_id == entry.policy_id && policy.digest == entry.sha256) {
                return Ok(());
            }
        }
        if required {
            return Err(ResponsePolicyError::MissingPolicy);
        }
        Ok(())
    }

    pub(super) fn registered(
        &'static self,
        reference: Option<&ResponsePolicyRef>,
        bytes: &[u8],
    ) -> Result<ResponsePolicy, ResponsePolicyError> {
        use sha2::{Digest as _, Sha256};

        let digest = Sha256::digest(bytes);
        let policy = if let Some(reference) = reference {
            let id = reference
                .policy_id
                .as_option()
                .ok_or(ResponsePolicyError::UnknownPolicyId)?;
            let entry = self
                .entries
                .iter()
                .find(|entry| entry.policy_id == id.value)
                .ok_or(ResponsePolicyError::UnknownPolicyId)?;
            let policy = entry.policy();
            policy.admit(reference)?;
            policy
        } else {
            self.entries
                .iter()
                .find(|entry| entry.sha256 == digest.as_slice())
                .ok_or(ResponsePolicyError::DigestMismatch)?
                .policy()
        };
        if digest.as_slice() != policy.digest {
            return Err(ResponsePolicyError::DigestMismatch);
        }
        policy.validate_document(bytes)
    }
}

#[cfg(test)]
mod tests;
