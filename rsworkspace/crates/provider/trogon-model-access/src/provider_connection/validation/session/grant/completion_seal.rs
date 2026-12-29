//! Retained primary-completion sealing materials for one live grant.
//!
//! A replacement grant has a new ticket ID. Bind the stable evidence and both
//! principals, never the ticket ID or an ephemeral lease.

use sha2::{Digest as _, Sha256};
use trogon_identity_types::SubjectPrincipal;
use trogon_session_store::{SessionAdmission, SessionAdmissionLease, SessionKey};
use uuid::Uuid;

use super::super::{GrantError, ReadyLaunchAuthority, RouteCredential, journal::Scope};
use super::PrimaryGrant;

/// Exact materials [`PrimaryGrant::completion_scope`] hashes for one retained grant.
#[derive(Clone)]
pub(in crate::provider_connection::validation::session) struct RetainedPrimaryCompletionSeal {
    tenant: super::super::TenantAccount,
    key: SessionKey,
    reader: SubjectPrincipal,
    ready_digest: [u8; 32],
    credential: [u8; 32],
    credential_kind: Vec<u8>,
    route_digest: [u8; 32],
    selection_digest: [u8; 32],
    plan_digest: [u8; 32],
    attempt: String,
    audience: String,
    model_name: String,
}

impl RetainedPrimaryCompletionSeal {
    fn capture<S, A, C, E, L, P>(grant: &PrimaryGrant<S, A, C, E, L, P>) -> Self
    where
        A: SessionAdmission,
        L: ReadyLaunchAuthority,
    {
        let version;
        let (credential, kind): ([u8; 32], Vec<u8>) = match &grant.route.credential {
            RouteCredential::Static(pin) => {
                version = pin.version().get().to_be_bytes();
                (*pin.credential_digest().as_bytes(), version.to_vec())
            }
            RouteCredential::OAuth(digest) => (*digest, b"oauth-relay.v1".to_vec()),
        };
        Self {
            tenant: grant.routes.tenant.clone(),
            key: grant.route.launch.key.clone(),
            reader: grant.reader.clone(),
            ready_digest: grant.ticket.ready_digest,
            credential,
            credential_kind: kind,
            route_digest: grant.ticket.route_digest,
            selection_digest: grant.ticket.selection_digest,
            plan_digest: *grant.route.identity.plan_digest(),
            attempt: grant.route.launch.attempt.clone(),
            audience: grant.ticket.audience.as_str().to_owned(),
            model_name: grant.route.identity.primary_model_name().to_owned(),
        }
    }

    pub(in crate::provider_connection::validation::session) fn tenant(&self) -> &super::super::TenantAccount {
        &self.tenant
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    pub fn reader(&self) -> &SubjectPrincipal {
        &self.reader
    }

    pub fn plan_digest(&self) -> &[u8; 32] {
        &self.plan_digest
    }

    pub fn attempt(&self) -> &str {
        &self.attempt
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    fn operation_digest(&self, domain: &[u8], prompt: &[u8; 32], writer: &SubjectPrincipal, turn: &str) -> [u8; 32] {
        let mut hash = Sha256::new();
        for part in [
            domain,
            self.ready_digest.as_slice(),
            prompt.as_slice(),
            self.credential.as_slice(),
            self.credential_kind.as_slice(),
            self.route_digest.as_slice(),
            self.selection_digest.as_slice(),
            self.plan_digest.as_slice(),
            self.attempt.as_bytes(),
            self.audience.as_bytes(),
            self.reader.to_string().as_bytes(),
            writer.to_string().as_bytes(),
            turn.as_bytes(),
            self.model_name.as_bytes(),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        hash.finalize().into()
    }

    pub(in crate::provider_connection::validation::session) fn completion_scope(
        &self,
        invocation: Uuid,
        prompt: &[u8; 32],
        writer: &SubjectPrincipal,
        turn: &str,
    ) -> Scope {
        let context = self.operation_digest(b"trogonai.primary-completion.v1", prompt, writer, turn);
        Scope {
            key: self.key.clone(),
            invocation,
            event: trogon_decider_runtime::CommandId::derive(&invocation, &context).event_id(0),
        }
    }

    /// Test-only seal with fixed digests for journal-backed evidence checks.
    #[cfg(test)]
    pub(in crate::provider_connection::validation::session) fn test_fixture(
        tenant: super::super::TenantAccount,
        key: SessionKey,
        reader: SubjectPrincipal,
        plan_digest: [u8; 32],
        attempt: impl Into<String>,
        model_name: impl Into<String>,
    ) -> Self {
        Self {
            tenant,
            key,
            reader,
            ready_digest: [1; 32],
            credential: [2; 32],
            credential_kind: 3u64.to_be_bytes().to_vec(),
            route_digest: [4; 32],
            selection_digest: [5; 32],
            plan_digest,
            attempt: attempt.into(),
            audience: "model-access".into(),
            model_name: model_name.into(),
        }
    }
}

impl<S, A, C, E, L, P> PrimaryGrant<S, A, C, E, L, P>
where
    A: SessionAdmission,
    L: ReadyLaunchAuthority,
{
    pub(in crate::provider_connection::validation::session) fn operation_digest(
        &self,
        domain: &[u8],
        prompt: &[u8; 32],
        writer: &SubjectPrincipal,
        turn: &str,
    ) -> [u8; 32] {
        RetainedPrimaryCompletionSeal::capture(self).operation_digest(domain, prompt, writer, turn)
    }

    pub(in crate::provider_connection::validation::session) fn completion_scope(
        &self,
        invocation: Uuid,
        prompt: &[u8; 32],
        writer: &SubjectPrincipal,
        turn: &str,
    ) -> Scope {
        RetainedPrimaryCompletionSeal::capture(self).completion_scope(invocation, prompt, writer, turn)
    }
}

impl<S, A, C, E, L, P> PrimaryGrant<S, A, C, E, L, P>
where
    A: SessionAdmission,
    L: ReadyLaunchAuthority,
    P: SessionAdmissionLease,
{
    /// Snapshot the exact completion sealing materials while the grant is live.
    pub(in crate::provider_connection::validation::session) fn retain_completion_seal(
        &self,
    ) -> Result<RetainedPrimaryCompletionSeal, GrantError> {
        self.lifetime.require_live()?;
        Ok(RetainedPrimaryCompletionSeal::capture(self))
    }
}
