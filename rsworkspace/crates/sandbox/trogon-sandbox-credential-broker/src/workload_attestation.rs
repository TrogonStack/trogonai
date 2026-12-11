use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use trogon_sandbox_contract::{CredentialError, TenantId};
use trogon_workload_identity::{
    ConfidentialHop, JwtAudience, JwtBundleSource, JwtSvidVerifier, JwtVerifierError, RegistrationSet, WorkloadRole,
};

use crate::constants::{ATTESTATION_LEEWAY, ATTESTATION_MAX_LIFETIME, MAX_SEEN_WORKLOAD_IDENTITIES};

fn refused(message: impl Into<String>) -> CredentialError {
    CredentialError::ScopeDenied {
        message: message.into(),
    }
}

/// Proves that a grant request comes from the agent its subject names, before the broker asks custody to sign
/// (ADR#0106 Decision 3, ADR#0098).
///
/// The request carries a JWT-SVID in [`WORKLOAD_IDENTITY_HEADER`](trogon_sandbox_contract::WORKLOAD_IDENTITY_HEADER).
/// It is accepted only when all of these hold, and refused otherwise:
///
/// - it arrived through a NATS server that requires TLS ([`ConfidentialHop::nats_tls_required`]);
/// - it verifies under the SPIRE JWT bundles, names the broker as its only audience, and expires within
///   [`ATTESTATION_MAX_LIFETIME`] (judged with [`ATTESTATION_LEEWAY`] of clock skew);
/// - the registration of its SPIFFE ID is an agent registration of the subject's tenant and agent;
/// - it carries a `jti` this broker has not accepted before. SPIRE adds one, and mints a fresh token for every
///   request instead of serving its cache, for an entry registered with `jwt_svid_include_jti`.
///
/// The NATS subject check still applies on top: the caller's NATS user may publish only on its own subject.
///
/// Accepted `jti`s are held in memory until their token expires. The broker runs as one replica and answers on a
/// plain subscription, so every request reaches this one cache. Running several replicas needs a shared cache
/// (NATS KV with a per-key TTL) first.
///
/// A bearer JWT-SVID is today's format. A WIMSE WIT-SVID with a Workload Proof Token bound to the NATS message is the
/// intended replacement once those drafts settle; it would slot in here behind the same header.
pub struct WorkloadAttestation {
    verifier: JwtSvidVerifier,
    registrations: RegistrationSet,
    seen: Mutex<HashMap<(String, String), SystemTime>>,
}

impl WorkloadAttestation {
    /// `audience` is the broker's own SPIFFE ID; `bundles` comes from the local SPIRE agent; `registrations` maps
    /// each agent's SPIFFE ID to its tenant and agent.
    pub fn new(
        audience: JwtAudience,
        bundles: JwtBundleSource,
        registrations: RegistrationSet,
    ) -> Result<Self, JwtVerifierError> {
        let verifier = JwtSvidVerifier::new(audience, bundles)
            .with_max_lifetime(ATTESTATION_MAX_LIFETIME)?
            .with_leeway(ATTESTATION_LEEWAY)?;
        Ok(Self {
            verifier,
            registrations,
            seen: Mutex::new(HashMap::new()),
        })
    }

    /// Returns the caller's SPIFFE ID once `credential` attests `agent` of `tenant`.
    pub(crate) fn attest(
        &self,
        credential: Option<&str>,
        hop: Option<&ConfidentialHop>,
        tenant: &TenantId,
        agent: &str,
        now: SystemTime,
    ) -> Result<String, CredentialError> {
        let credential = credential.ok_or_else(|| refused("the request carries no workload identity"))?;
        let hop =
            hop.ok_or_else(|| refused("the NATS server does not require TLS, so no workload identity is accepted"))?;
        let verified = self
            .verifier
            .verify(credential, hop)
            .map_err(|error| refused(format!("workload identity refused: {}", error.code())))?;
        let spiffe_id = verified.workload_id().as_spiffe_id();
        if self.registrations.expires_at() <= now {
            return Err(refused("the workload registrations have expired"));
        }
        let registered = self
            .registrations
            .binding(spiffe_id)
            .filter(|binding| binding.role() == WorkloadRole::Agent)
            .filter(|binding| binding.tenant() == tenant.as_str())
            .is_some_and(|binding| binding.application_id().is_some_and(|id| id.as_str() == agent));
        if !registered {
            return Err(refused(format!(
                "{spiffe_id} is not registered as agent {agent} of tenant {tenant}"
            )));
        }
        let jwt_id = verified
            .jwt_id()
            .ok_or_else(|| refused("the workload identity has no jti; register the agent with jwt_svid_include_jti"))?;
        let spiffe_id = spiffe_id.to_string();
        self.remember(spiffe_id.clone(), jwt_id.to_owned(), verified.expires_at(), now)?;
        Ok(spiffe_id)
    }

    /// Records a token as used until it can no longer verify, and refuses one already recorded.
    fn remember(
        &self,
        spiffe_id: String,
        jwt_id: String,
        expires_at: SystemTime,
        now: SystemTime,
    ) -> Result<(), CredentialError> {
        let mut seen = self
            .seen
            .lock()
            .map_err(|_| refused("the replay cache is unavailable"))?;
        if seen.len() >= MAX_SEEN_WORKLOAD_IDENTITIES {
            seen.retain(|_, until| *until > now);
        }
        if seen.len() >= MAX_SEEN_WORKLOAD_IDENTITIES {
            return Err(refused("too many workload identities are in use; try again shortly"));
        }
        let key = (spiffe_id, jwt_id);
        match seen.get(&key) {
            Some(until) if *until > now => Err(refused("the workload identity was already used")),
            _ => {
                seen.insert(key, expires_at + ATTESTATION_LEEWAY + Duration::from_secs(1));
                Ok(())
            }
        }
    }
}
