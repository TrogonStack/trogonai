use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Serialize;
use serde_json::Value;
use trogon_aauth_verify::jwk_thumbprint;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::Digest;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};

use super::{WorkloadConfirmationKeyError, WorkloadConfirmationKeyFuture, WorkloadConfirmationKeySource};

#[derive(Clone, Debug)]
struct GatewayRegistrations(Vec<(WorkloadPrincipal, AttestedConfirmationKey)>);

impl WorkloadConfirmationKeySource for GatewayRegistrations {
    fn key_for<'a>(
        &'a self,
        principal: &'a WorkloadPrincipal,
        thumbprint: &'a Digest,
    ) -> WorkloadConfirmationKeyFuture<'a> {
        Box::pin(async move {
            self.0
                .iter()
                .find(|(registered, key)| registered == principal && key.require_grant_thumbprint(thumbprint).is_ok())
                .map(|(_, key)| key.clone())
                .ok_or(WorkloadConfirmationKeyError::NotFound)
        })
    }
}

/// The attested confirmation keys a relay can use, indexed by their grant
/// thumbprints. A request's grant selects the key; the caller never does.
#[derive(Clone, Debug)]
pub struct ConfirmationKeyring {
    keys: Vec<AttestedConfirmationKey>,
    gateways: Option<Arc<GatewayRegistrations>>,
}

impl ConfirmationKeyring {
    pub fn new(keys: Vec<AttestedConfirmationKey>) -> Result<Self, ConfirmationKeyringError> {
        if keys.is_empty() {
            return Err(ConfirmationKeyringError::Empty);
        }
        for (index, key) in keys.iter().enumerate() {
            if keys[..index].iter().any(|seen| seen.key_id == key.key_id) {
                return Err(ConfirmationKeyringError::Duplicate);
            }
        }
        Ok(Self { keys, gateways: None })
    }

    pub fn from_public_jwks(jwks: &[Value]) -> Result<Self, ConfirmationKeyringError> {
        let keys = jwks
            .iter()
            .map(AttestedConfirmationKey::from_public_jwk)
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(keys)
    }

    /// Load trusted gateway registrations separately from Session keys. A
    /// gateway-only listener can run without installing any Session keys.
    pub fn from_registered_jwks(
        tenant: &str,
        session_jwks: &[Value],
        gateways: impl IntoIterator<Item = (WorkloadPrincipal, Value)>,
    ) -> Result<Self, ConfirmationKeyringError> {
        let mut keys = session_jwks
            .iter()
            .map(AttestedConfirmationKey::from_public_jwk)
            .collect::<Result<Vec<_>, _>>()?;
        let mut principals = Vec::new();
        for (principal, jwk) in gateways {
            if principal.role.as_known() != Some(WorkloadRole::LlmGateway)
                || principal.tenant != tenant
                || tenant.is_empty()
                || principal.project.is_empty()
                || principal.application_id.is_some()
                || !principal.spiffe_id.starts_with("spiffe://")
            {
                return Err(ConfirmationKeyringError::InvalidGatewayPrincipal);
            }
            principals.push(principal);
            keys.push(AttestedConfirmationKey::from_public_jwk(&jwk)?);
        }
        let mut ring = Self::new(keys)?;
        if !principals.is_empty() {
            let registrations = principals
                .into_iter()
                .zip(ring.keys.drain(session_jwks.len()..))
                .collect();
            ring.gateways = Some(Arc::new(GatewayRegistrations(registrations)));
        }
        Ok(ring)
    }

    pub(crate) fn workload_source(&self) -> Option<Arc<dyn WorkloadConfirmationKeySource>> {
        self.gateways
            .clone()
            .map(|source| source as Arc<dyn WorkloadConfirmationKeySource>)
    }

    #[must_use]
    pub fn key_for(&self, thumbprint: &Digest) -> Option<&AttestedConfirmationKey> {
        if thumbprint.algorithm != "sha256" || thumbprint.value.len() != 32 {
            return None;
        }
        self.keys.iter().find(|key| {
            URL_SAFE_NO_PAD
                .decode(key.key_id())
                .is_ok_and(|decoded| decoded == thumbprint.value)
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfirmationKeyringError {
    #[error("at least one confirmation key is required")]
    Empty,
    #[error("a gateway key must name an LLM Gateway replica in the relay tenant")]
    InvalidGatewayPrincipal,
    #[error("confirmation keys must have distinct key ids")]
    Duplicate,
    #[error(transparent)]
    AttestedKey(#[from] AttestedKeyError),
}

#[derive(Serialize)]
struct PublicJwk {
    crv: &'static str,
    kty: &'static str,
    x: String,
}

/// The service-attested Ed25519 confirmation key for one live grant.
///
/// The key is never read from the request. The caller obtains it from
/// service state and proves it is the key named by the grant's
/// `confirmation_key_thumbprint` before admission can use it.
#[derive(Clone, Debug)]
pub struct AttestedConfirmationKey {
    verifying_key: VerifyingKey,
    key_id: String,
}

impl AttestedConfirmationKey {
    /// Builds an attested key from raw Ed25519 public-key bytes.
    pub fn from_ed25519_public_key(bytes: [u8; 32]) -> Result<Self, AttestedKeyError> {
        let verifying_key = VerifyingKey::from_bytes(&bytes).map_err(|_| AttestedKeyError::InvalidPublicKey)?;
        let jwk = serde_json::to_value(PublicJwk {
            crv: "Ed25519",
            kty: "OKP",
            x: URL_SAFE_NO_PAD.encode(bytes),
        })
        .map_err(|_| AttestedKeyError::InvalidJwk)?;
        let key_id = jwk_thumbprint(&jwk).map_err(|_| AttestedKeyError::InvalidJwk)?;
        Ok(Self { verifying_key, key_id })
    }

    /// Builds an attested key from a public OKP JWK held in service state.
    pub fn from_public_jwk(jwk: &Value) -> Result<Self, AttestedKeyError> {
        if jwk.get("d").is_some()
            || jwk.get("kty").and_then(Value::as_str) != Some("OKP")
            || jwk.get("crv").and_then(Value::as_str) != Some("Ed25519")
        {
            return Err(AttestedKeyError::InvalidJwk);
        }
        let encoded = jwk
            .get("x")
            .and_then(Value::as_str)
            .ok_or(AttestedKeyError::InvalidJwk)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| AttestedKeyError::InvalidJwk)?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| AttestedKeyError::InvalidJwk)?;
        if URL_SAFE_NO_PAD.encode(bytes) != encoded {
            return Err(AttestedKeyError::InvalidJwk);
        }
        let mut key = Self::from_ed25519_public_key(bytes)?;
        key.key_id = jwk_thumbprint(jwk).map_err(|_| AttestedKeyError::InvalidJwk)?;
        Ok(key)
    }

    /// The unpadded base64url RFC 7638 SHA-256 public OKP JWK thumbprint.
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Requires this key to be the one named by the live grant.
    pub fn require_grant_thumbprint(&self, thumbprint: &Digest) -> Result<(), AttestedKeyError> {
        if thumbprint.algorithm != "sha256" || thumbprint.value.len() != 32 {
            return Err(AttestedKeyError::InvalidGrantThumbprint);
        }
        let raw = URL_SAFE_NO_PAD
            .decode(&self.key_id)
            .map_err(|_| AttestedKeyError::InvalidJwk)?;
        if raw != thumbprint.value {
            return Err(AttestedKeyError::ThumbprintMismatch);
        }
        Ok(())
    }

    pub(crate) fn verify(&self, message: &[u8], signature: &Signature) -> bool {
        self.verifying_key.verify_strict(message, signature).is_ok()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AttestedKeyError {
    #[error("attested key is not a public Ed25519 OKP JWK")]
    InvalidJwk,
    #[error("attested key bytes are not an Ed25519 public key")]
    InvalidPublicKey,
    #[error("grant confirmation key thumbprint is invalid")]
    InvalidGrantThumbprint,
    #[error("attested key does not match the grant confirmation key thumbprint")]
    ThumbprintMismatch,
}
