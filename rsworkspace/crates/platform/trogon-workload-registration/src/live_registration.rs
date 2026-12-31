use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use async_nats::jetstream::stream::Config;
use buffa::Message;
use buffa_types::google::protobuf::Timestamp;
use trogon_workload_identity::constants::{MAX_BINDINGS, MAX_REGISTRATION_LIFETIME, MAX_ROOTS};
use trogon_workload_identity::{RegistrationBinding, RegistrationSet, WorkloadRole};
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{
    RegistrationSnapshot, WorkloadRole as WireRole,
};

use crate::registration_plane::RegistrationPlane;
use crate::{MAX_SNAPSHOT_BYTES, RegistrationError, RegistrationScope, ScopeName, StreamProfile};

/// Why a published registration snapshot was not accepted.
#[derive(Debug, thiserror::Error)]
pub enum RegistrationProjectionError {
    #[error("registration projection exceeds its byte bound")]
    TooLarge,
    #[error("registration projection cannot be decoded")]
    Malformed(#[source] buffa::DecodeError),
    #[error("registration projection does not match the configured scope or recovery fence")]
    Scope,
    #[error("registration projection has no current bounded validity")]
    Validity,
    #[error("registration projection is invalid")]
    Registration(#[source] trogon_workload_identity::RegistrationError),
}

/// The reading side of one scope's live registration: where the producer publishes it and how to accept what it
/// published. A reader needs only the scope and its recovery fence, never the approval key.
#[derive(Debug, Clone)]
pub struct LiveRegistration {
    scope: RegistrationScope,
    recovery_fence: NonZeroU64,
    profile: StreamProfile,
}

impl LiveRegistration {
    pub fn new(
        tenant: &str,
        project: &str,
        trust_domain: &str,
        recovery_fence: NonZeroU64,
    ) -> Result<Self, RegistrationError> {
        let scope = RegistrationScope::new(ScopeName::new(tenant)?, ScopeName::new(project)?, trust_domain)?;
        let profile = StreamProfile::for_scope(&scope, recovery_fence);
        Ok(Self {
            scope,
            recovery_fence,
            profile,
        })
    }

    /// The key-value bucket the producer publishes this scope's snapshot to.
    pub fn bucket(&self) -> &str {
        self.profile.live_bucket()
    }

    /// The snapshot's key in [`bucket`](Self::bucket).
    pub fn key(&self) -> String {
        self.scope.key()
    }

    /// The subject the snapshot is stored under in [`bucket`](Self::bucket)'s stream.
    pub fn subject(&self) -> String {
        self.profile.live_subject()
    }

    /// The stream configuration the producer provisions for [`bucket`](Self::bucket); a reader accepts no other.
    pub fn stream_config(&self) -> Config {
        self.profile.live_config()
    }

    /// Refuses a bucket whose stream is not exactly the protected profile the producer provisions.
    pub fn check_stream(&self, actual: &Config) -> Result<(), RegistrationError> {
        self.profile.validate(actual, RegistrationPlane::Live)
    }

    /// Accepts `payload` as this scope's registration set when it is current at `now`.
    pub fn decode(&self, payload: &[u8], now: SystemTime) -> Result<RegistrationSet, RegistrationProjectionError> {
        decode_registration_snapshot(
            payload,
            self.scope.tenant().as_str(),
            self.scope.project().as_str(),
            self.scope.trust_domain().as_str(),
            self.recovery_fence,
            now,
        )
    }
}

/// Decodes a live `RegistrationSnapshot` and accepts it only when it, and every binding in it, belongs to `tenant`,
/// `project` and `trust_domain` in `recovery_fence`, and it is valid at `now` for at most
/// [`MAX_REGISTRATION_LIFETIME`].
pub fn decode_registration_snapshot(
    payload: &[u8],
    tenant: &str,
    project: &str,
    trust_domain: &str,
    recovery_fence: NonZeroU64,
    now: SystemTime,
) -> Result<RegistrationSet, RegistrationProjectionError> {
    if payload.len() > MAX_SNAPSHOT_BYTES {
        return Err(RegistrationProjectionError::TooLarge);
    }
    let message = RegistrationSnapshot::decode_from_slice(payload).map_err(RegistrationProjectionError::Malformed)?;
    if message.tenant != tenant || message.project != project || message.recovery_fence != recovery_fence.get() {
        return Err(RegistrationProjectionError::Scope);
    }
    let issued_at = system_time(message.issued_at.as_option())?;
    let expires_at = system_time(message.expires_at.as_option())?;
    let lifetime = expires_at
        .duration_since(issued_at)
        .map_err(|_| RegistrationProjectionError::Validity)?;
    if issued_at > now || expires_at <= now || lifetime.is_zero() || lifetime > MAX_REGISTRATION_LIFETIME {
        return Err(RegistrationProjectionError::Validity);
    }
    let invalid = |error| RegistrationProjectionError::Registration(error);
    if message.bindings.len() > MAX_BINDINGS || message.approved_root_sha256.len() > MAX_ROOTS {
        return Err(invalid(trogon_workload_identity::RegistrationError::Bounds));
    }
    let bindings = message
        .bindings
        .into_iter()
        .map(|binding| {
            let role = match binding.role.as_known() {
                Some(WireRole::WORKLOAD_ROLE_EGRESS_PROXY) => WorkloadRole::EgressProxy,
                Some(WireRole::WORKLOAD_ROLE_AGENT) => WorkloadRole::Agent,
                Some(WireRole::WORKLOAD_ROLE_SUPERVISOR) => WorkloadRole::Supervisor,
                Some(WireRole::WORKLOAD_ROLE_FILES) => WorkloadRole::Files,
                Some(WireRole::WORKLOAD_ROLE_LLM_GATEWAY) => WorkloadRole::LlmGateway,
                _ => return Err(invalid(trogon_workload_identity::RegistrationError::Binding)),
            };
            let binding = RegistrationBinding::new(
                &binding.spiffe_id,
                &binding.tenant,
                &binding.project,
                role,
                binding.application_id.as_deref(),
            )
            .map_err(invalid)?;
            if binding.tenant() != tenant
                || binding.project() != project
                || binding.spiffe_id().trust_domain().as_str() != trust_domain
            {
                return Err(RegistrationProjectionError::Scope);
            }
            Ok(binding)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let roots = message
        .approved_root_sha256
        .into_iter()
        .map(|root| {
            root.try_into()
                .map_err(|_| invalid(trogon_workload_identity::RegistrationError::Bounds))
        })
        .collect::<Result<Vec<[u8; 32]>, _>>()?;
    let revision = |value| NonZeroU64::new(value).ok_or(invalid(trogon_workload_identity::RegistrationError::Revision));
    RegistrationSet::new(
        recovery_fence,
        revision(message.registration_revision)?,
        revision(message.trust_revision)?,
        expires_at,
        bindings,
        roots,
    )
    .map_err(invalid)
}

fn system_time(timestamp: Option<&Timestamp>) -> Result<SystemTime, RegistrationProjectionError> {
    let timestamp = timestamp.ok_or(RegistrationProjectionError::Validity)?;
    if timestamp.seconds <= 0 || !(0..1_000_000_000).contains(&timestamp.nanos) {
        return Err(RegistrationProjectionError::Validity);
    }
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::new(timestamp.seconds as u64, timestamp.nanos as u32))
        .ok_or(RegistrationProjectionError::Validity)
}

#[cfg(test)]
mod tests;
