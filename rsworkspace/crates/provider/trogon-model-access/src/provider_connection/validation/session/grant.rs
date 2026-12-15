//! In-process primary grants. The model service keeps the authority leases
//! and replay state. Only the opaque ticket goes to the trusted supervisor.

mod dispatch;
mod harness;
mod proof;

pub use dispatch::{DispatchError, PrimaryStream};
pub use harness::{PrimaryBackend, PrimaryHostOperation};

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Instant,
};

use ed25519_dalek::Signature;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use trogon_decider_runtime::StreamRead;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{CombinedLease, ManagedReadyPlanIdentity};
use trogon_session_store::{
    ReadyPlanAuthority, SessionAdmissionLease, SessionFactCodec, SessionKey, SessionRuntime, wire,
};
use trogonai_harness_gateway::PRIMARY_MAX_OUTPUT_TOKENS;
use uuid::Uuid;

use super::constants::{MAX_BODY_BYTES, MAX_INVOCATIONS, MAX_LIFETIME};
use super::{
    PrimaryTarget, ReadyChallenge, ReadyEvidenceReader, ReadyLaunchAuthority, SessionRouteError, SessionRoutes,
    VerifiedReadyRoute,
};

#[derive(Debug, thiserror::Error)]
pub enum GrantError {
    #[error(transparent)]
    Route(#[from] SessionRouteError),
    #[error("the model service denied this primary grant")]
    Denied,
    #[error("the primary grant expired")]
    Expired,
    #[error("the primary grant or its authority was withdrawn")]
    Revoked,
    #[error("the request proof does not match the primary grant")]
    Proof,
    #[error("the primary request does not match the admitted provider profile")]
    Request,
    #[error("this model invocation has already been admitted")]
    Replay,
    #[error("the primary invocation claim could not be confirmed")]
    ClaimUnconfirmed,
    #[error("the primary grant has reached its invocation limit")]
    Exhausted,
    #[error("model access authority is unavailable")]
    Unavailable,
}

/// Separate from Session read access. The model service must approve this
/// caller, audience, driver release and exact selection under current policy.
pub trait PrimaryGrantAuthority: Send + Sync {
    type Lease: SessionAdmissionLease;

    fn audience(&self) -> &NatsToken;

    fn authorize(
        &self,
        reader: &SubjectPrincipal,
        route: &VerifiedReadyRoute,
    ) -> impl Future<Output = Result<Option<Self::Lease>, GrantError>> + Send;
}

/// Recorded assistant message UUID and exact serialized POST body.
pub struct PrimaryInvocation<'a> {
    pub id: Uuid,
    pub body: &'a [u8],
}

impl PrimaryInvocation<'_> {
    fn check_size(&self) -> Result<(), GrantError> {
        if self.id.is_nil() || !(1..=MAX_BODY_BYTES).contains(&self.body.len()) {
            return Err(GrantError::Request);
        }
        Ok(())
    }

    fn check_converse(&self) -> Result<[u8; 32], GrantError> {
        // Bedrock addresses the model in the URI. Only the host's canonical
        // encoding of a single text prompt is eligible for this grant.
        let request: serde_json::Value = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
        let text = request["messages"][0]["content"][0]["text"]
            .as_str()
            .ok_or(GrantError::Request)?;
        if text.is_empty() || self.body != super::bedrock::request_body(text, PRIMARY_MAX_OUTPUT_TOKENS as u32) {
            return Err(GrantError::Request);
        }
        Ok(Sha256::digest(text.as_bytes()).into())
    }

    fn check_profile(&self, model: &str) -> Result<[u8; 32], GrantError> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TextRequest {
            model: String,
            stream: bool,
            store: bool,
            input: String,
            max_output_tokens: u64,
        }
        // Serde also accepts positional arrays for structs. Responses requires an object.
        if self.body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return Err(GrantError::Request);
        }
        let request: TextRequest = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
        if request.model != model
            || !request.stream
            || request.store
            || request.input.is_empty()
            || request.max_output_tokens != PRIMARY_MAX_OUTPUT_TOKENS
        {
            return Err(GrantError::Request);
        }
        Ok(Sha256::digest(request.input.as_bytes()).into())
    }
}

pub struct PrimaryProof(pub(super) Signature);

pub struct PrimaryGrantTicket {
    target: PrimaryTarget,
    id: Uuid,
    audience: NatsToken,
    ready_digest: [u8; 32],
    selection_digest: [u8; 32],
    route_digest: [u8; 32],
}

impl PrimaryGrantTicket {
    pub(super) fn message_for(
        &self,
        challenge: &ReadyChallenge,
        audience: &NatsToken,
        invocation: &PrimaryInvocation<'_>,
    ) -> Result<Vec<u8>, GrantError> {
        if &self.audience != audience || self.ready_digest != challenge.digest {
            return Err(GrantError::Proof);
        }
        invocation.check_size()?;
        Ok(proof::message(self, invocation))
    }
}

/// The original owners and authenticated reader are fixed at issuance.
/// Dropping this handle withdraws authority from any open stream.
pub struct PrimaryGrant<S, A, C, E, L: ReadyLaunchAuthority, P> {
    routes: Arc<SessionRoutes<E, L>>,
    sessions: Arc<SessionRuntime<S, A, C>>,
    reader: SubjectPrincipal,
    route: VerifiedReadyRoute,
    ticket: PrimaryGrantTicket,
    lifetime: Arc<GrantLifetime<L::Lease, P>>,
    used: Mutex<HashSet<Uuid>>,
    #[cfg(test)]
    pub(in crate::provider_connection::validation::session) transport:
        Mutex<Option<crate::provider_connection::transport::ProviderTransport>>,
}

impl<S, A, C, E, L: ReadyLaunchAuthority, P> PrimaryGrant<S, A, C, E, L, P> {
    /// Resolve a single text generation recorded before grant issuance.
    /// This lookup alone gives no permission to dispatch.
    pub fn primary_invocation_id(&self, turn_id: &str) -> Result<Uuid, GrantError> {
        self.route.turns.resolve(turn_id).ok_or(GrantError::Denied)
    }
}

impl<S, A, C, E, L: ReadyLaunchAuthority, P> Drop for PrimaryGrant<S, A, C, E, L, P> {
    fn drop(&mut self) {
        self.lifetime.revoked.cancel();
    }
}

struct GrantLifetime<L, P> {
    authority: CombinedLease<L, P>,
    deadline: Instant,
    revoked: CancellationToken,
}

impl<L: SessionAdmissionLease, P: SessionAdmissionLease> GrantLifetime<L, P> {
    fn require_live(&self) -> Result<(), GrantError> {
        if Instant::now() >= self.deadline.min(self.authority.deadline()) {
            return Err(GrantError::Expired);
        }
        if self.revoked.is_cancelled() || self.authority.require_live().is_err() {
            self.revoked.cancel();
            return Err(GrantError::Revoked);
        }
        Ok(())
    }

    async fn while_live<T>(&self, work: impl Future<Output = T>) -> Result<T, GrantError> {
        self.require_live()?;
        let result = tokio::select! {
            biased;
            () = self.revoked.cancelled() => return Err(GrantError::Revoked),
            () = self.authority.withdrawn() => {
                self.revoked.cancel();
                return Err(GrantError::Revoked);
            }
            () = tokio::time::sleep_until(self.deadline.min(self.authority.deadline()).into()) => return Err(GrantError::Expired),
            result = work => result,
        };
        self.require_live()?;
        Ok(result)
    }
}

impl<E: ReadyEvidenceReader, L: ReadyLaunchAuthority> SessionRoutes<E, L> {
    /// Reopen live Session authority instead of accepting a cached Ready snapshot.
    pub async fn issue_primary<S, A, C, P>(
        self: &Arc<Self>,
        sessions: &Arc<SessionRuntime<S, A, C>>,
        reader: &SubjectPrincipal,
        key: &SessionKey,
        attempt: &str,
        digest: &wire::Digest,
        policy: &P,
    ) -> Result<PrimaryGrant<S, A, C, E, L, P::Lease>, GrantError>
    where
        S: StreamRead<SessionKey>,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
        C: SessionFactCodec,
        P: PrimaryGrantAuthority,
    {
        let (route, launch, launch_deadline) = self.verify_leased(sessions, reader, key, attempt, digest).await?;
        let parameters = &route.identity.primary().selection.parameters;
        if parameters.contract.message_type != "google.protobuf.Empty" || !parameters.configuration_bytes.is_empty() {
            return Err(GrantError::Denied);
        }
        let deadline = launch_deadline.min(Instant::now() + MAX_LIFETIME);
        let audience = policy.audience().clone();
        let approval = tokio::select! {
            biased;
            () = launch.withdrawn() => return Err(GrantError::Revoked),
            () = tokio::time::sleep_until(deadline.into()) => return Err(GrantError::Expired),
            approval = policy.authorize(reader, &route) => approval?.ok_or(GrantError::Denied)?,
        };
        let authority = CombinedLease::new(launch, approval);
        let grant = PrimaryGrant {
            routes: self.clone(),
            sessions: sessions.clone(),
            reader: reader.clone(),
            ticket: PrimaryGrantTicket {
                target: route.target.clone(),
                id: Uuid::new_v4(),
                audience,
                ready_digest: route.ready_digest,
                selection_digest: *route.identity.selection_digest(),
                route_digest: *route.identity.route_digest(),
            },
            route,
            lifetime: Arc::new(GrantLifetime {
                deadline: deadline.min(authority.deadline()),
                authority,
                revoked: CancellationToken::new(),
            }),
            used: Mutex::new(HashSet::new()),
            #[cfg(test)]
            transport: Mutex::new(None),
        };
        // Policy lookup can overlap cancellation, revocation or a new attempt.
        grant.revalidate().await?;
        Ok(grant)
    }
}

impl<S, A, C, E, L, P> PrimaryGrant<S, A, C, E, L, P>
where
    S: StreamRead<SessionKey>,
    A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
    C: SessionFactCodec,
    E: ReadyEvidenceReader,
    L: ReadyLaunchAuthority,
    P: SessionAdmissionLease,
{
    pub fn ticket(&self) -> &PrimaryGrantTicket {
        &self.ticket
    }

    pub fn revoke(&self) {
        self.lifetime.revoked.cancel();
    }

    pub(super) async fn during_turn<T>(&self, work: impl Future<Output = T>) -> Result<T, GrantError> {
        self.lifetime.while_live(work).await
    }

    pub(super) async fn revalidate(&self) -> Result<VerifiedReadyRoute, GrantError> {
        self.lifetime.require_live()?;
        let launch = &self.route.launch;
        let digest = wire::Digest {
            algorithm: "sha256".into(),
            value: self.route.identity.plan_digest().to_vec(),
        };
        let current = match self
            .lifetime
            .while_live(
                self.routes
                    .verify_ready(&self.sessions, &self.reader, &launch.key, &launch.attempt, &digest),
            )
            .await?
        {
            Ok(route) => route,
            Err(error) => {
                if !matches!(error, SessionRouteError::Unavailable) {
                    self.revoke();
                }
                return Err(error.into());
            }
        };
        if current.target != self.ticket.target
            || current.ready_digest != self.ticket.ready_digest
            || current.identity.route_digest() != &self.ticket.route_digest
            || current.identity.selection_digest() != &self.ticket.selection_digest
            || current.credential != self.route.credential
        {
            self.revoke();
            return Err(GrantError::Denied);
        }
        self.lifetime.require_live()?;
        Ok(current)
    }

    async fn revalidate_invocation(&self, id: Uuid) -> Result<(), GrantError> {
        let current = self.revalidate().await?;
        if !self.route.turns.retained(id, &current.turns) {
            return Err(GrantError::Denied);
        }
        Ok(())
    }

    /// Admit one invocation after conversion. This consumes its id even if
    /// the downstream outcome is unknown. It never releases a credential.
    pub async fn admit(&self, invocation: &PrimaryInvocation<'_>, proof: &PrimaryProof) -> Result<(), GrantError> {
        self.lifetime.require_live()?;
        invocation.check_size()?;
        let launch = &self.route.launch;
        proof::verify(&self.ticket, invocation, &launch.confirmation_key, &proof.0)?;
        let prompt = match self.ticket.target {
            PrimaryTarget::Responses => {
                invocation.check_profile(&self.route.identity.primary().route.provider_model.value)?
            }
            PrimaryTarget::Converse(_) => invocation.check_converse()?,
        };
        self.revalidate_invocation(invocation.id).await?;
        if !self.route.turns.matches_prompt(invocation.id, prompt) {
            return Err(GrantError::Denied);
        }
        {
            let mut used = self.used.lock().map_err(|_| GrantError::Unavailable)?;
            self.lifetime.require_live()?;
            if used.contains(&invocation.id) {
                return Err(GrantError::Replay);
            }
            if used.len() >= MAX_INVOCATIONS {
                return Err(GrantError::Exhausted);
            }
            used.insert(invocation.id);
        }
        self.lifetime
            .while_live(self.routes.stores.invocations.claim(&self.routes.tenant, invocation.id))
            .await??;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converse_admission_requires_the_exact_single_prompt_and_budget() {
        let check = |body: &[u8]| {
            PrimaryInvocation {
                id: Uuid::new_v4(),
                body,
            }
            .check_converse()
        };
        let valid = super::super::bedrock::request_body("hello", 4096);
        assert_eq!(check(&valid).unwrap(), <[u8; 32]>::from(Sha256::digest(b"hello")));
        let original: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        for (path, value) in [
            ("/inferenceConfig/maxTokens", serde_json::json!(4097)),
            ("/messages/0/role", serde_json::json!("assistant")),
            ("/messages/0/content/0/text", serde_json::json!("")),
            (
                "/messages/0/content",
                serde_json::json!([{"text":"hello"},{"text":"extra"}]),
            ),
        ] {
            let mut request = original.clone();
            *request.pointer_mut(path).unwrap() = value;
            assert!(matches!(
                check(&serde_json::to_vec(&request).unwrap()),
                Err(GrantError::Request)
            ));
        }
        let mut extra = original;
        extra["tools"] = serde_json::json!([]);
        assert!(matches!(
            check(&serde_json::to_vec(&extra).unwrap()),
            Err(GrantError::Request)
        ));
    }

    #[test]
    fn primary_text_request_rejects_ambiguous_or_unpinned_provider_options() {
        let check = |body: &[u8]| {
            PrimaryInvocation {
                id: Uuid::new_v4(),
                body,
            }
            .check_profile("pinned")
        };
        check(br#" {"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":4096}"#).unwrap();
        for invalid in [
            r#"{"model":"pinned","stream":true,"store":false,"input":"ok"}"#,
            r#"{"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":4097}"#,
            r#"{"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":0}"#,
            r#"{"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":4096,"max_output_tokens":4096}"#,
            r#"["pinned",true,false,"ok",4096]"#,
            r#"{"model":"pinned","stream":false,"store":false,"input":"ok","max_output_tokens":4096}"#,
            r#"{"model":"pinned","stream":true,"store":true,"input":"ok","max_output_tokens":4096}"#,
            r#"{"model":"pinned","stream":true,"store":false,"input":"","max_output_tokens":4096}"#,
            r#"{"model":"pinned","stream":true,"store":false,"input":"ok","tools":[],"max_output_tokens":4096}"#,
            r#"{"model":"pinned","stream":true,"store":false,"input":"ok","model":"other","max_output_tokens":4096}"#,
        ] {
            assert!(matches!(check(invalid.as_bytes()), Err(GrantError::Request)));
        }
        let nil = PrimaryInvocation {
            id: Uuid::nil(),
            body: b"abc",
        };
        assert!(matches!(nil.check_size(), Err(GrantError::Request)));
        let oversized = vec![0; MAX_BODY_BYTES + 1];
        let large = PrimaryInvocation {
            id: Uuid::new_v4(),
            body: &oversized,
        };
        assert!(matches!(large.check_size(), Err(GrantError::Request)));
    }
}
