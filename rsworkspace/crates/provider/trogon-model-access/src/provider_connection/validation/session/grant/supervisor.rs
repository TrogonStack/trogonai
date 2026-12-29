//! Supervisor side of a single managed launch. Model Access receives public
//! measurements and proof, never the attempt's signing key.

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
use ed25519_dalek::{Signature, VerifyingKey};
use tokio::sync::Mutex;
use trogon_connector_relay::RelayConfirmationKey;
use zeroize::Zeroizing;

use super::super::{
    ATTESTATION_TIMEOUT, JetStreamReadyEvidencePublisher, ReadyConfiguration, ReadyLaunch, ReadySignatures,
};
use super::{
    GrantError, NatsToken, PrimaryGrantTicket, PrimaryInvocation, PrimaryProof, ReadyChallenge, SessionRouteError,
    VerifiedReadyRoute, wire,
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
        Self::from_key(key)
    }

    /// Generate one per-attempt key for both Ready proofs and signed HTTP
    /// requests. Keep both handles in the trusted host and register only the
    /// public key. A replacement supervisor must start a new attempt.
    pub fn generate_with_relay_key() -> Result<(Self, RelayConfirmationKey), SessionRouteError> {
        let mut seed = Zeroizing::new([0u8; 32]);
        aws_lc_rs::rand::fill(seed.as_mut_slice()).map_err(|_| SessionRouteError::Unavailable)?;
        let key = Ed25519KeyPair::from_seed_unchecked(seed.as_slice()).map_err(|_| SessionRouteError::Unavailable)?;
        let relay = RelayConfirmationKey::from_seed(*seed).map_err(|_| SessionRouteError::Unavailable)?;
        Ok((Self::from_key(key)?, relay))
    }

    fn from_key(key: Ed25519KeyPair) -> Result<Self, SessionRouteError> {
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
    pub(in super::super) fn matches_launch(&self, expected: &ReadyLaunch) -> bool {
        expected == &self.launch
    }

    pub(in super::super) async fn confirms(&self, route: &VerifiedReadyRoute) -> bool {
        self.challenge.digest == route.ready_digest && self.confirmed.lock().await.is_some()
    }

    /// Send only this message to the deployment's supervisor signer.
    pub fn supervisor_message(&self) -> Vec<u8> {
        self.challenge.supervisor_message()
    }

    /// Called only by the host for an already converted primary request.
    /// The expected audience comes from the supervisor's own deployment.
    pub async fn prove_primary(
        &self,
        ticket: &PrimaryGrantTicket,
        audience: &NatsToken,
        invocation: &PrimaryInvocation<'_>,
    ) -> Result<PrimaryProof, GrantError> {
        if self.confirmed.lock().await.is_none() {
            return Err(GrantError::Denied);
        }
        let message = ticket.message_for(&self.challenge, audience, invocation)?;
        let signature = self.key.try_sign(&message).map_err(|_| GrantError::Unavailable)?;
        Ok(PrimaryProof(
            Signature::from_slice(signature.as_ref()).map_err(|_| GrantError::Unavailable)?,
        ))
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
        let mut confirmed = tokio::time::timeout(ATTESTATION_TIMEOUT, self.confirmed.lock())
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

    /// Check an independent execution owner's pins and claim against this
    /// supervisor's confirmed publication. Reconstructs the Ready challenge
    /// from those pins, requires an exact matching confirmed locator, and
    /// re-reads the stored object on every call. Never signs or mints a claim.
    pub async fn verify_publication(
        &self,
        expected: &ReadyLaunch,
        measured: ReadyConfiguration<'_>,
        claim: &wire::ClaimCheck,
    ) -> Result<(), SessionRouteError> {
        if !self.matches_launch(expected) {
            return Err(SessionRouteError::Attestation);
        }
        let challenge = expected.challenge(measured)?;
        if challenge != self.challenge {
            return Err(SessionRouteError::Attestation);
        }
        let confirmed = tokio::time::timeout(ATTESTATION_TIMEOUT, self.confirmed.lock())
            .await
            .map_err(|_| SessionRouteError::Unavailable)?;
        if confirmed.as_ref() != Some(claim) {
            return Err(SessionRouteError::Attestation);
        }
        drop(confirmed);
        self.publisher.confirm(&self.launch, claim).await
    }
}

#[cfg(test)]
mod tests;
