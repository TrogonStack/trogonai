//! Detached Ready signatures. Model Access reconstructs every signed field
//! from launch authority and Session history. The object supplies no keys,
//! identity, algorithm selection or policy.

use std::time::Instant;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};
use trogon_aauth_verify::jwk_thumbprint;
use trogon_session_plan::wire::agent::agent_implementation::Implementation;
use trogon_session_store::{ReadyAttemptEvidence, SessionAdmissionLease};

use super::{ManagedReadyPlanIdentity, SessionKey, SessionRouteError, TenantAccount};
use SessionRouteError::Attestation;

/// A deployment must obtain these pins from its authenticated execution
/// inventory and release registry, independently of the Ready object. The
/// confirmation key must be unique to this launch and held by the supervisor.
pub trait ReadyLaunchAuthority: Send + Sync {
    type Lease: SessionAdmissionLease;

    fn authorize(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
    ) -> impl Future<Output = Result<Option<(ReadyLaunch, Self::Lease)>, SessionRouteError>> + Send;
}

/// Measured by the supervisor. Independently reconstructed by Model Access
/// from the authorized launch. All artifact and configuration hashes are SHA-256.
#[derive(Clone, PartialEq, Eq)]
pub struct ReadyLaunch {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub attempt: String,
    pub execution_subject: String,
    pub start_digest: [u8; 32],
    pub host_artifact_digest: [u8; 32],
    pub supervisor_artifact_digest: [u8; 32],
    pub product_artifact_digest: [u8; 32],
    pub adapter_artifact_digest: [u8; 32],
    pub supervisor_key: VerifyingKey,
    pub confirmation_key: VerifyingKey,
}

/// The extension and configuration actually loaded for this attempt.
pub struct ReadyConfiguration<'a> {
    pub plan_digest: &'a [u8; 32],
    pub extension_id: &'a str,
    pub version: &'a str,
    pub definition_digest: &'a [u8; 32],
    pub configuration_digest: &'a [u8; 32],
    pub effective_runtime_digest: &'a [u8; 32],
}

impl<'a> ReadyConfiguration<'a> {
    pub(super) fn from_plan(plan: &'a ManagedReadyPlanIdentity) -> Result<Self, SessionRouteError> {
        let implementation = plan.implementation();
        let Some(Implementation::RegisteredExtension(extension)) = &implementation.implementation else {
            return Err(Attestation);
        };
        let definition = &implementation.definition_digest;
        if definition.algorithm != "sha256" {
            return Err(Attestation);
        }
        Ok(Self {
            plan_digest: plan.plan_digest(),
            extension_id: &extension.extension_id,
            version: &extension.version,
            definition_digest: definition.value.as_slice().try_into().map_err(|_| Attestation)?,
            configuration_digest: plan.configuration_digest(),
            effective_runtime_digest: plan.effective_runtime_digest(),
        })
    }
}

impl ReadyLaunch {
    pub(super) fn for_attempt(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
        evidence: &ReadyAttemptEvidence<ManagedReadyPlanIdentity>,
    ) -> Result<ReadyChallenge, SessionRouteError> {
        let plan = evidence.identity();
        if &self.tenant != tenant
            || &self.key != key
            || self.attempt != attempt
            || plan.session_key() != key
            || evidence.start_digest() != &self.start_digest
            || evidence.host_artifact_digest() != &self.host_artifact_digest
            || evidence
                .remote_subject()
                .is_some_and(|subject| subject != self.execution_subject)
        {
            return Err(Attestation);
        }
        self.challenge(ReadyConfiguration::from_plan(plan)?)
    }

    /// Sign the two distinct messages outside Model Access. Both commit to
    /// the same scoped measurements and RFC 7638 confirmation thumbprint.
    pub fn challenge(&self, config: ReadyConfiguration<'_>) -> Result<ReadyChallenge, SessionRouteError> {
        if self.supervisor_key.is_weak()
            || self.confirmation_key.is_weak()
            || self.supervisor_key == self.confirmation_key
            || self.execution_subject.trim().is_empty()
            || self.attempt.is_empty()
            || config.extension_id.is_empty()
            || config.version.is_empty()
        {
            return Err(Attestation);
        }
        #[derive(serde::Serialize)]
        struct ConfirmationJwk {
            kty: &'static str,
            crv: &'static str,
            x: String,
        }
        let jwk = serde_json::to_value(ConfirmationJwk {
            kty: "OKP",
            crv: "Ed25519",
            x: URL_SAFE_NO_PAD.encode(self.confirmation_key.as_bytes()),
        })
        .map_err(|_| Attestation)?;
        let thumbprint = jwk_thumbprint(&jwk).map_err(|_| Attestation)?;
        let mut digest = Sha256::new();
        digest.update(b"trogonai.ready.registered-extension.v1\0");
        for field in [
            self.tenant.as_str(),
            self.key.namespace().as_str(),
            self.key.session_id(),
            &self.attempt,
            &self.execution_subject,
            config.extension_id,
            config.version,
            &thumbprint,
        ] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        for field in [
            &self.start_digest,
            &self.host_artifact_digest,
            &self.supervisor_artifact_digest,
            &self.product_artifact_digest,
            &self.adapter_artifact_digest,
            self.supervisor_key.as_bytes(),
            config.plan_digest,
            config.definition_digest,
            config.configuration_digest,
            config.effective_runtime_digest,
        ] {
            digest.update(field);
        }
        Ok(ReadyChallenge {
            digest: digest.finalize().into(),
            supervisor: self.supervisor_key,
            confirmation: self.confirmation_key,
            thumbprint,
        })
    }
}

#[derive(PartialEq, Eq)]
pub struct ReadyChallenge {
    pub(super) digest: [u8; 32],
    supervisor: VerifyingKey,
    confirmation: VerifyingKey,
    thumbprint: String,
}

pub struct ReadySignatures {
    pub supervisor: Signature,
    pub confirmation: Signature,
}

impl ReadyChallenge {
    pub fn supervisor_message(&self) -> Vec<u8> {
        [b"trogonai.ready.supervisor.v1\0".as_slice(), &self.digest].concat()
    }

    pub fn confirmation_message(&self) -> Vec<u8> {
        [b"trogonai.ready.confirmation.v1\0".as_slice(), &self.digest].concat()
    }

    /// Return only a verified, fixed-width pair of detached signatures for publication.
    pub fn seal(&self, signatures: ReadySignatures) -> Result<Vec<u8>, SessionRouteError> {
        let bytes = [signatures.supervisor.to_bytes(), signatures.confirmation.to_bytes()].concat();
        self.verify(&bytes)?;
        Ok(bytes)
    }

    pub(super) fn verify(&self, bytes: &[u8]) -> Result<&str, SessionRouteError> {
        let pair: &[u8; 128] = bytes.try_into().map_err(|_| Attestation)?;
        let (supervisor, confirmation) = pair.split_at(64);
        self.supervisor
            .verify_strict(
                &self.supervisor_message(),
                &Signature::from_slice(supervisor).map_err(|_| Attestation)?,
            )
            .map_err(|_| Attestation)?;
        self.confirmation
            .verify_strict(
                &self.confirmation_message(),
                &Signature::from_slice(confirmation).map_err(|_| Attestation)?,
            )
            .map_err(|_| Attestation)?;
        Ok(&self.thumbprint)
    }
}

/// Retain the original deadline even if a lease implementation later extends it.
pub(super) async fn while_live<T>(
    lease: &impl SessionAdmissionLease,
    work: impl Future<Output = Result<T, SessionRouteError>>,
) -> Result<T, SessionRouteError> {
    let deadline = lease.deadline();
    let check = || {
        lease.require_live().map_err(|_| Attestation)?;
        if Instant::now() >= deadline.min(lease.deadline()) {
            return Err(Attestation);
        }
        Ok(())
    };
    check()?;
    let result = tokio::select! {
        biased;
        () = lease.withdrawn() => return Err(Attestation),
        () = tokio::time::sleep_until(deadline.into()) => return Err(Attestation),
        result = work => result,
    };
    check()?;
    result
}

#[cfg(test)]
pub(super) mod tests;
