//! Authoritative `InvocationAuditSource` over the protected connection audit
//! history.
//!
//! The relay journal is not consulted for the accepted fact. This adapter
//! resolves the Connection from the live grant record, reads the exact
//! accepted `ConnectionAuditFact` from the protected audit stream, and returns
//! it with the durable JetStream acknowledgement. A journal-only row therefore
//! cannot authorize anything.
//!
//! Correlation is a separate binding. `ConnectionAuditFact` has no correlation
//! field, so a caller that needs authoritative correlation must supply a
//! `CorrelationProof` backed by the owner's durable record (for the relay, the
//! accepted row of its invocation journal). The default proof is explicitly
//! caller-supplied and is intended for local tests only.

use std::future::Future;

use std::time::SystemTime;

use trogon_connection_audit::{AuditAuthorization, AuditReadError, AuditReadQuery, AuditedFact, ConnectionAuditReader};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef, ConnectionRef, InvocationId, PrincipalId,
};
use trogonai_connections_proto::grants::v1alpha1::connection_grant_terms::Holder;

use super::facts::{AdmissionError, AuditedInvocation, InvocationAcknowledgement};
use super::ports::{ConnectionGrantStateSource, InvocationAuditSource, InvocationQuery};

mod relay;

pub use relay::{RelayCorrelationOpenError, RelayJournalCorrelation};

/// Reads the accepted fact from the protected audit stream.
pub trait ProtectedAuditReader: Send + Sync {
    fn accepted(&self, query: AuditReadQuery) -> impl Future<Output = Result<AuditedFact, AuditReadError>> + Send;
}

impl ProtectedAuditReader for ConnectionAuditReader {
    async fn accepted(&self, query: AuditReadQuery) -> Result<AuditedFact, AuditReadError> {
        ConnectionAuditReader::accepted(self, &query).await
    }
}

/// Proves the correlation id from an owner record rather than from the
/// acquisition request.
pub trait CorrelationProof: Send + Sync {
    fn prove(&self, query: &InvocationQuery)
    -> impl Future<Output = Result<AuditCorrelationId, AdmissionError>> + Send;

    fn prove_with_receipt(
        &self,
        query: &InvocationQuery,
    ) -> impl Future<Output = Result<ConnectionCorrelationEvidence, AdmissionError>> + Send {
        async move {
            Ok(ConnectionCorrelationEvidence {
                correlation: self.prove(query).await?,
                receipt: None,
            })
        }
    }
}

pub struct ConnectionCorrelationEvidence {
    correlation: AuditCorrelationId,
    receipt: Option<InvocationAcknowledgement>,
}

/// The identity-probe binding. No grant, mode, generation or permit exists.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityProbeAuditQuery {
    pub tenant_id: NodeId,
    pub attempt_ref: AuthorizationAttemptRef,
    pub invocation_id: InvocationId,
    pub correlation_id: AuditCorrelationId,
    pub connection: Option<ConnectionRef>,
}

/// Proves an identity probe's correlation from its owner record.
pub trait IdentityProbeCorrelationProof: Send + Sync {
    fn prove(
        &self,
        query: &IdentityProbeAuditQuery,
    ) -> impl Future<Output = Result<AuditCorrelationId, AdmissionError>> + Send;
}

/// Explicit non-authoritative correlation for local tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct CallerSuppliedIdentityProbeCorrelation;

impl IdentityProbeCorrelationProof for CallerSuppliedIdentityProbeCorrelation {
    async fn prove(&self, query: &IdentityProbeAuditQuery) -> Result<AuditCorrelationId, AdmissionError> {
        Ok(query.correlation_id.clone())
    }
}

/// The accepted identity-probe fact. It never carries a grant.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityProbeAuditEvidence {
    pub acknowledgement: InvocationAcknowledgement,
    pub fact: ConnectionAuditFact,
    pub tenant_id: NodeId,
    pub invocation_id: InvocationId,
    pub correlation_id: AuditCorrelationId,
    pub attempt_ref: AuthorizationAttemptRef,
    pub connection_ref: ConnectionRef,
    pub principal: PrincipalId,
    pub accepted_at: SystemTime,
}

use trogonai_connection_audit_proto::audit::v1alpha1::ConnectionAuditFact;

/// Reads the accepted identity-probe fact from the protected audit history.
#[derive(Clone)]
pub struct IdentityProbeAuditHistory<R, P = CallerSuppliedIdentityProbeCorrelation> {
    audit: R,
    correlation: P,
}

impl<R> IdentityProbeAuditHistory<R, CallerSuppliedIdentityProbeCorrelation> {
    /// Local-test constructor. Production composition must use
    /// [`Self::with_correlation_proof`].
    pub fn local(audit: R) -> Self {
        Self {
            audit,
            correlation: CallerSuppliedIdentityProbeCorrelation,
        }
    }
}

impl<R, P> IdentityProbeAuditHistory<R, P> {
    pub const fn with_correlation_proof(audit: R, correlation: P) -> Self {
        Self { audit, correlation }
    }

    pub const fn audit(&self) -> &R {
        &self.audit
    }
}

impl<R, P> IdentityProbeAuditHistory<R, P>
where
    R: ProtectedAuditReader,
    P: IdentityProbeCorrelationProof,
{
    pub async fn accepted(&self, query: IdentityProbeAuditQuery) -> Result<IdentityProbeAuditEvidence, AdmissionError> {
        let correlation = self.correlation.prove(&query).await?;
        if correlation != query.correlation_id {
            return Err(AdmissionError::Denied("audit correlation"));
        }
        let read = AuditReadQuery::new(
            query.tenant_id.clone(),
            query.invocation_id.clone(),
            AuditAuthorization::IdentityProbe(query.attempt_ref.clone()),
            correlation,
            query.connection.clone(),
        )
        .map_err(|_| AdmissionError::Denied("audit query"))?;
        let audited = self.audit.accepted(read).await.map_err(map_read)?;
        let ack = audited.acknowledgement;
        if ack.key().tenant() != &query.tenant_id
            || ack.key().invocation() != &query.invocation_id
            || ack.key().attempt_ref() != Some(&query.attempt_ref)
            || ack.key().correlation() != &query.correlation_id
        {
            return Err(AdmissionError::Denied("audit acknowledgement"));
        }
        let fact = audited.fact;
        let connection_ref = fact
            .connection_ref
            .as_option()
            .cloned()
            .ok_or(AdmissionError::Denied("audit connection"))?;
        let principal = fact
            .principal
            .as_option()
            .cloned()
            .ok_or(AdmissionError::Denied("audit principal"))?;
        let accepted_at = fact
            .occurred_at
            .as_option()
            .and_then(super::timestamp_to_system)
            .ok_or(AdmissionError::Denied("audit time"))?;
        Ok(IdentityProbeAuditEvidence {
            acknowledgement: InvocationAcknowledgement {
                event_id: ack.event_id().to_owned(),
                stream: ack.stream().to_owned(),
                sequence: ack.sequence(),
                invocation_id: query.invocation_id.clone(),
                correlation_id: query.correlation_id.clone(),
            },
            fact,
            tenant_id: query.tenant_id,
            invocation_id: query.invocation_id,
            correlation_id: query.correlation_id,
            attempt_ref: query.attempt_ref,
            connection_ref,
            principal,
            accepted_at,
        })
    }
}

/// Explicit non-authoritative correlation for local tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct CallerSuppliedCorrelation;

impl CorrelationProof for CallerSuppliedCorrelation {
    async fn prove(&self, query: &InvocationQuery) -> Result<AuditCorrelationId, AdmissionError> {
        Ok(query.correlation_id.clone())
    }
}

/// Joins the protected audit fact with the exact grant and correlation.
#[derive(Clone)]
pub struct ConnectionAuditHistory<R, G, P = CallerSuppliedCorrelation> {
    audit: R,
    grants: G,
    correlation: P,
}

impl<R, G> ConnectionAuditHistory<R, G, CallerSuppliedCorrelation> {
    /// Local-test constructor. Production composition must use
    /// [`Self::with_correlation_proof`] so correlation is owner-proven.
    pub fn local(audit: R, grants: G) -> Self {
        Self {
            audit,
            grants,
            correlation: CallerSuppliedCorrelation,
        }
    }
}

impl<R, G, P> ConnectionAuditHistory<R, G, P> {
    pub const fn with_correlation_proof(audit: R, grants: G, correlation: P) -> Self {
        Self {
            audit,
            grants,
            correlation,
        }
    }

    pub const fn audit(&self) -> &R {
        &self.audit
    }

    pub const fn grants(&self) -> &G {
        &self.grants
    }
}

impl<R, G, P> InvocationAuditSource for ConnectionAuditHistory<R, G, P>
where
    R: ProtectedAuditReader,
    G: ConnectionGrantStateSource,
    P: CorrelationProof,
{
    async fn accepted(&self, query: InvocationQuery) -> Result<AuditedInvocation, AdmissionError> {
        let ConnectionCorrelationEvidence { correlation, receipt } =
            self.correlation.prove_with_receipt(&query).await?;
        if correlation != query.correlation_id {
            return Err(AdmissionError::Denied("audit correlation"));
        }
        let grant = self.grants.grant_state(&query.grant_ref).await?;
        if grant.grant_ref != query.grant_ref || grant.stream_revision == 0 {
            return Err(AdmissionError::Denied("audit grant"));
        }
        let terms = grant
            .grant
            .terms
            .as_option()
            .ok_or(AdmissionError::Denied("audit grant"))?;
        if terms.resource_parent.as_option() != query.grant_ref.resource_parent.as_option() {
            return Err(AdmissionError::Denied("audit grant"));
        }
        let connection = terms
            .connection_ref
            .as_option()
            .cloned()
            .ok_or(AdmissionError::Denied("audit grant"))?;
        let authorization = match terms.holder.as_ref() {
            Some(Holder::Workload(holder)) => AuditAuthorization::ModelInference(super::workload::audited_use(
                holder,
                &query.grant_ref,
                &query.tenant_id,
            )?),
            Some(Holder::SessionAttempt(_)) => AuditAuthorization::Granted(query.grant_ref.clone()),
            None => return Err(AdmissionError::Denied("audit grant holder")),
        };
        let read = AuditReadQuery::new(
            query.tenant_id.clone(),
            query.invocation_id.clone(),
            authorization.clone(),
            correlation,
            Some(connection.clone()),
        )
        .map_err(|_| AdmissionError::Denied("audit query"))?;
        let audited = self.audit.accepted(read).await.map_err(map_read)?;
        let ack = audited.acknowledgement;
        if ack.key().tenant() != &query.tenant_id
            || ack.key().invocation() != &query.invocation_id
            || ack.key().authorization() != &authorization
            || ack.key().connection() != &connection
            || ack.key().correlation() != &query.correlation_id
            || receipt.is_some_and(|receipt| {
                receipt.event_id != ack.event_id()
                    || receipt.stream != ack.stream()
                    || receipt.sequence != ack.sequence()
            })
        {
            return Err(AdmissionError::Denied("audit acknowledgement"));
        }
        Ok(AuditedInvocation {
            acknowledgement: InvocationAcknowledgement {
                event_id: ack.event_id().to_owned(),
                stream: ack.stream().to_owned(),
                sequence: ack.sequence(),
                invocation_id: query.invocation_id,
                correlation_id: query.correlation_id,
            },
            fact: audited.fact,
        })
    }
}

fn map_read(error: AuditReadError) -> AdmissionError {
    match error {
        AuditReadError::NotAccepted(_) => AdmissionError::Denied("invocation not accepted"),
        AuditReadError::NotFound
        | AuditReadError::Unavailable
        | AuditReadError::Stream(_)
        | AuditReadError::Decode
        | AuditReadError::SubjectMismatch
        | AuditReadError::Ambiguous
        | AuditReadError::InvalidSequence
        | AuditReadError::Key(_) => AdmissionError::Unavailable,
    }
}
