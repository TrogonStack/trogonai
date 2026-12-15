//! Supervisor side of a single managed launch. The gateway receives public
//! measurements and proof, never the attempt's signing key.

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
use ed25519_dalek::{Signature, VerifyingKey};
use tokio::sync::Mutex;

use super::{
    JetStreamReadyEvidencePublisher, ReadyChallenge, ReadyConfiguration, ReadyLaunch, ReadySignatures,
    SessionRouteError, wire,
};

/// Generate once per attempt. Register only the public key with the launch
/// owner over its authenticated channel before announcing Ready.
pub struct AttemptConfirmationKey {
    key: Ed25519KeyPair,
    public: VerifyingKey,
}

impl AttemptConfirmationKey {
    pub fn generate() -> Result<Self, SessionRouteError> {
        let key = Ed25519KeyPair::generate().map_err(|_| SessionRouteError::Unavailable)?;
        let public = VerifyingKey::try_from(key.public_key().as_ref()).map_err(|_| SessionRouteError::Unavailable)?;
        Ok(Self { key, public })
    }

    pub fn public_key(&self) -> VerifyingKey {
        self.public
    }

    /// Consume this key so that the supervisor cannot prepare a second
    /// launch or a different configuration with it.
    pub fn prepare(
        self,
        launch: ReadyLaunch,
        measured: ReadyConfiguration<'_>,
        publisher: JetStreamReadyEvidencePublisher,
    ) -> Result<SupervisorReady, SessionRouteError> {
        if launch.confirmation_key != self.public {
            return Err(SessionRouteError::Attestation);
        }
        let challenge = launch.challenge(measured)?;
        Ok(SupervisorReady {
            key: self.key,
            launch,
            challenge,
            publisher,
            confirmed: Mutex::new(None),
        })
    }
}

/// Retain this handle in the supervisor until the attempt ends. A restarted
/// supervisor must start a new attempt with a fresh confirmation key.
pub struct SupervisorReady {
    key: Ed25519KeyPair,
    launch: ReadyLaunch,
    challenge: ReadyChallenge,
    publisher: JetStreamReadyEvidencePublisher,
    confirmed: Mutex<Option<wire::ClaimCheck>>,
}

impl SupervisorReady {
    /// Send only this message to the deployment's supervisor signer.
    pub fn supervisor_message(&self) -> Vec<u8> {
        self.challenge.supervisor_message()
    }

    /// Concurrent retries share the first confirmed locator. If that object
    /// disappears or changes, never silently substitute a fresh claim.
    pub async fn publish(&self, supervisor: Signature) -> Result<wire::ClaimCheck, SessionRouteError> {
        let proof = self
            .key
            .try_sign(&self.challenge.confirmation_message())
            .map_err(|_| SessionRouteError::Unavailable)?;
        let bytes = self.challenge.seal(ReadySignatures {
            supervisor,
            confirmation: Signature::from_slice(proof.as_ref()).map_err(|_| SessionRouteError::Unavailable)?,
        })?;
        let mut confirmed = tokio::time::timeout(super::ATTESTATION_TIMEOUT, self.confirmed.lock())
            .await
            .map_err(|_| SessionRouteError::Unavailable)?;
        let launch = &self.launch;
        if let Some(claim) = confirmed.as_ref() {
            self.publisher.confirm(launch, claim).await?;
            return Ok(claim.clone());
        }
        let claim = self
            .publisher
            .publish(&launch.tenant, &launch.key, &launch.attempt, &bytes)
            .await
            .map_err(|_| SessionRouteError::Unavailable)?;
        *confirmed = Some(claim.clone());
        Ok(claim)
    }
}
