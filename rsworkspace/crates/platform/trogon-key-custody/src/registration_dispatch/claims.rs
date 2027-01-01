//! Global KeyRef claims.
//!
//! A claim is an atomic, durable idempotency record keyed by the service-minted
//! KeyRef. The first bind command to create it owns that reference; a different
//! command can never append a second binding for it. Replaying the same command
//! with the same request is idempotent.

use async_nats::jetstream::kv::{self, CreateErrorKind};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::Enumeration as _;
use buffa::Message as _;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use trogon_key_management::{KeyCapability, KeyRef};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use super::{BindExternalKeyRequest, VerifiedRegistrationOwner};

/// The immutable request identity that owns one KeyRef.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRefClaim {
    command_id: String,
    key_backend_id: String,
    tenant: String,
    expected_revision: u64,
    purpose: String,
    required_capabilities: Vec<i32>,
    locator: Vec<u8>,
}

impl std::fmt::Debug for KeyRefClaim {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("KeyRefClaim")
            .field("command_id", &self.command_id)
            .field("key_backend_id", &self.key_backend_id)
            .field("tenant", &self.tenant)
            .field("expected_revision", &self.expected_revision)
            .field("purpose", &self.purpose)
            .field("required_capabilities", &self.required_capabilities)
            .finish_non_exhaustive()
    }
}

impl KeyRefClaim {
    pub(crate) fn from_request(owner: &VerifiedRegistrationOwner, request: &BindExternalKeyRequest) -> Self {
        Self {
            command_id: request.command_id.to_string(),
            key_backend_id: owner.key_backend_id.clone(),
            tenant: owner.tenant.as_str().to_string(),
            expected_revision: request.expected_revision,
            purpose: request.purpose.as_str().to_string(),
            required_capabilities: request
                .required_capabilities
                .iter()
                .map(|capability| match capability {
                    KeyCapability::EnvelopeWrapping => pb::KeyCapability::EnvelopeWrapping.to_i32(),
                    KeyCapability::JwsSigning => pb::KeyCapability::JwsSigning.to_i32(),
                })
                .collect(),
            locator: request.locator.encode_to_vec(),
        }
    }

    pub fn command_id(&self) -> &str {
        &self.command_id
    }

    pub fn key_backend_id(&self) -> &str {
        &self.key_backend_id
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn purpose(&self) -> &str {
        &self.purpose
    }

    pub fn required_capabilities(&self) -> &[i32] {
        &self.required_capabilities
    }

    pub fn locator(&self) -> &[u8] {
        &self.locator
    }
}

/// Atomically claims a service-minted KeyRef for one bind request.
///
/// Implementations must make `claim` atomic: concurrent calls for the same
/// KeyRef with different claims must not both return `true`.
pub trait KeyRefClaims: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn claim(&self, key_ref: &KeyRef, claim: &KeyRefClaim) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// JetStream KV-backed KeyRef claims.
///
/// The caller supplies a durable bucket. It must not be the rebuildable
/// projection bucket: a claim is authority for global KeyRef uniqueness, not a
/// derived read model.
#[derive(Clone, Debug)]
pub struct KvKeyRefClaims {
    store: kv::Store,
    prefix: String,
}

impl KvKeyRefClaims {
    pub fn new(store: kv::Store) -> Self {
        Self {
            store,
            prefix: "key_ref_claim.".to_string(),
        }
    }

    fn key(&self, key_ref: &KeyRef) -> String {
        format!("{}{}", self.prefix, URL_SAFE_NO_PAD.encode(key_ref.as_str().as_bytes()))
    }
}

impl KeyRefClaims for KvKeyRefClaims {
    type Error = KvKeyRefClaimsError;

    async fn claim(&self, key_ref: &KeyRef, claim: &KeyRefClaim) -> Result<bool, Self::Error> {
        let key = self.key(key_ref);
        let encoded = Bytes::from(serde_json::to_vec(claim)?);
        match self.store.create(&key, encoded.clone()).await {
            Ok(_) => Ok(true),
            Err(source) if source.kind() == CreateErrorKind::AlreadyExists => {
                let Some(entry) = self.store.entry(&key).await? else {
                    return Ok(false);
                };
                if matches!(entry.operation, kv::Operation::Delete | kv::Operation::Purge) {
                    return match self.store.create(&key, encoded).await {
                        Ok(_) => Ok(true),
                        Err(source) if source.kind() == CreateErrorKind::AlreadyExists => Ok(false),
                        Err(source) => Err(source.into()),
                    };
                }
                let existing: KeyRefClaim = serde_json::from_slice(&entry.value)?;
                Ok(&existing == claim)
            }
            Err(source) => Err(source.into()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KvKeyRefClaimsError {
    #[error("key ref claim create failed: {0}")]
    Create(#[from] kv::CreateError),
    #[error("key ref claim read failed: {0}")]
    Entry(#[from] kv::EntryError),
    #[error("key ref claim codec failed: {0}")]
    Json(#[from] serde_json::Error),
}
