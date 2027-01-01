//! A Console can attest only to the browser it authenticated. The Connector
//! service derives the initiator binding using its own keys and reads the
//! attestation for this exact request before issuing a consent redirect.

mod constants;

use std::num::NonZeroU32;

use async_nats::jetstream::kv;
use async_trait::async_trait;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts;
use trogonai_connections_proto::control::v1alpha1 as control;

use crate::admin::{AdminContext, AdminNamespace};
use crate::authorization_attempts::{
    BrowserProof, CallbackSession, ConsentAction, ConsentContext, ConsentMutationKey,
    callback_gateway::InitiatorBindingKeys,
};

use super::{ConsentTrustContext, ConsentTrustError, TrustedConsentContext};
pub use constants::BROWSER_PROOFS_BUCKET;

#[derive(Clone, Copy)]
pub enum BrowserMutation<'a> {
    Connect(&'a control::StartConnectRequest),
    Reconnect(&'a control::ReconnectRequest),
}

pub(super) fn owned_by(owner: Option<&types::ConnectionOwner>, principal: &str) -> bool {
    matches!(owner.and_then(|value| value.owner.as_ref()),
        Some(types::connection_owner::Owner::Person(person)) if
            person.principal_id.as_option().is_some_and(|id| id.value == principal))
}

struct Binding {
    key: ConsentMutationKey,
    fingerprint: [u8; 32],
}

impl BrowserMutation<'_> {
    fn bind(self, context: &ConsentContext) -> Result<Binding, ConsentTrustError> {
        let (action, parent, mutation, bytes) = match self {
            Self::Connect(request)
                if owned_by(request.owner.as_option(), &context.principal)
                    && matches!(request.target.as_option().and_then(|target|target.method.as_ref()),
                    Some(control::connect_target::Method::Oauth(options)) if options.optional_scopes.is_empty()) =>
            {
                (
                    ConsentAction::StartConnect,
                    request.parent.as_option(),
                    request.mutation.as_option(),
                    request.encode_to_vec(),
                )
            }
            Self::Reconnect(request) if request.additional_scopes.is_empty() => (
                ConsentAction::Reconnect,
                request
                    .resource
                    .as_option()
                    .and_then(|name| name.resource_parent.as_option()),
                request.mutation.as_option(),
                request.encode_to_vec(),
            ),
            Self::Connect(_) | Self::Reconnect(_) => return Err(ConsentTrustError::Denied),
        };
        let id = mutation
            .and_then(|m| m.request_id.as_option())
            .ok_or(ConsentTrustError::Denied)?;
        let parent = parent.ok_or(ConsentTrustError::Denied)?;
        let key = ConsentMutationKey::new(context, action, parent, &id.value);
        if key.tenant.is_empty() || key.principal.is_empty() || key.parent.is_empty() || id.value.is_empty() {
            return Err(ConsentTrustError::Denied);
        }
        let mut digest = Sha256::new();
        digest.update(b"connector.browser-mutation.v1\0");
        digest.update(key.attempt_id().value.as_bytes());
        digest.update(bytes);
        Ok(Binding {
            key,
            fingerprint: digest.finalize().into(),
        })
    }
}

fn unavailable() -> ConsentTrustError {
    ConsentTrustError::Unavailable("browser binding unavailable".to_owned())
}

/// This private bucket accepts creates only from the authenticated Console.
/// The control service reads it. It never contains the browser cookie.
#[derive(Clone)]
pub struct BrowserRegistry(kv::Store);

impl BrowserRegistry {
    pub fn new(bucket: kv::Store) -> Result<Self, ConsentTrustError> {
        let config = &bucket.stream.cached_info().config;
        if bucket.name != BROWSER_PROOFS_BUCKET
            || config.max_age.is_zero()
            || config.max_age > constants::MAX_AGE
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        {
            return Err(ConsentTrustError::Denied);
        }
        Ok(Self(bucket))
    }

    pub async fn register(
        &self,
        context: &ConsentContext,
        request: BrowserMutation<'_>,
        digest: &attempts::BrowserBindingDigest,
    ) -> Result<ConsentMutationKey, ConsentTrustError> {
        let binding = request.bind(context)?;
        if digest.value.len() != 32 {
            return Err(ConsentTrustError::Denied);
        }
        let mut record = binding.fingerprint.to_vec();
        record.extend_from_slice(&digest.value);
        let key = binding.key.attempt_id().value;
        if self.0.create(key.clone(), record.clone().into()).await.is_err() {
            let existing = self
                .0
                .get(key)
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(unavailable)?;
            if existing.as_ref() != record.as_slice() {
                return Err(ConsentTrustError::Denied);
            }
        }
        Ok(binding.key)
    }
}

/// Supply to TrustedConsentResolver alongside the live project and catalog
/// authorities. State signing and callback verification must use the same
/// signing version and initiator key ring as this deployment.
pub struct BrowserConsentTrust {
    registry: BrowserRegistry,
    initiators: InitiatorBindingKeys,
    signing_version: NonZeroU32,
}

impl BrowserConsentTrust {
    pub fn new(registry: BrowserRegistry, initiators: InitiatorBindingKeys, signing_version: NonZeroU32) -> Self {
        Self {
            registry,
            initiators,
            signing_version,
        }
    }
}

#[async_trait]
impl ConsentTrustContext for BrowserConsentTrust {
    async fn establish(
        &self,
        _context: &AdminContext,
        _project: &types::ProjectResourceParent,
    ) -> Result<TrustedConsentContext, ConsentTrustError> {
        Err(ConsentTrustError::Denied)
    }

    fn requires_person_owner(&self) -> bool {
        true
    }

    async fn establish_request(
        &self,
        context: &AdminContext,
        project: &types::ProjectResourceParent,
        request: BrowserMutation<'_>,
    ) -> Result<TrustedConsentContext, ConsentTrustError> {
        let AdminNamespace::Tenant(tenant) = &context.namespace else {
            return Err(ConsentTrustError::Denied);
        };
        let binding = request.bind(&ConsentContext {
            tenant: tenant.clone(),
            principal: context.principal.clone(),
        })?;
        if project
            .project_id
            .as_option()
            .is_none_or(|id| id.value != binding.key.parent)
        {
            return Err(ConsentTrustError::Denied);
        }
        let attempt = binding.key.attempt_id();
        let record = self
            .registry
            .0
            .get(&attempt.value)
            .await
            .map_err(|_| unavailable())?
            .ok_or(ConsentTrustError::Denied)?;
        if record.len() != 64 || record[..32] != binding.fingerprint {
            return Err(ConsentTrustError::Denied);
        }
        let session = CallbackSession {
            tenant_account_id: tenant.clone(),
            principal_id: context.principal.clone(),
        };
        let initiator_binding = self
            .initiators
            .current_binding(&session, &attempt)
            .ok_or(ConsentTrustError::Denied)?;
        Ok(TrustedConsentContext {
            tenant_account_id: tenant.clone(),
            principal_id: context.principal.clone(),
            project: project.clone(),
            browser: BrowserProof {
                initiator_binding,
                state_nonce_id: attempts::StateNonceId {
                    value: hex::encode(binding.fingerprint),
                },
                state_signing_version: attempts::StateSigningKeyVersion {
                    value: self.signing_version.get(),
                },
                browser_binding_digest: attempts::BrowserBindingDigest {
                    value: record[32..].to_vec(),
                },
            },
        })
    }
}

#[cfg(test)]
mod tests;
