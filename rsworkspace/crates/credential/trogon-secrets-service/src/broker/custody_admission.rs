//! Committed-dispatch admission for native Credential Broker custody.
//!
//! `CommittedCustody` first proves that the acquisition stream contains the
//! exact dispatch intent. This adapter then rebuilds the original admission
//! from authoritative history before custody may select material. It never
//! reads stored credential bytes: credential generation comes from the live
//! role binding and the `secrets/credentials` metadata fold.

use std::error::Error;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use buffa_types::google::protobuf::Timestamp;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_proto::connections::types::v1alpha1::{
    ConnectionRef, CredentialResourceParent, PrincipalId, ProjectResourceParent, credential_resource_parent,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::secrets::broker::state::v1alpha1::Acquisition;
use trogonai_proto::secrets::broker::state::v1alpha1::acquisition::Phase;
use trogonai_proto::secrets::broker::v1alpha1::{
    AcquisitionAcceptance, AcquisitionRef, acquisition_method, acquisition_purpose,
};
use trogonai_proto::secrets::credentials::state::v1alpha1::Credential;
use trogonai_proto::secrets::credentials::v1alpha1::{
    CredentialConnectionSubject, CredentialKind, CredentialLifecycle, CredentialPurpose, credential_subject,
};
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::acquisition::read_acquisition;
use super::admission::{
    AdmissionError, AdmissionLeaseState, ConnectionStandingSource, DEFAULT_INVOCATION_WINDOW, EgressPolicySource,
    ExecutorRegistration, ExecutorRegistry, GrantHistory, InvocationEvidenceSource, InvocationQuery, NativeAdmission,
    PermitHistory, request_from_acceptance, use_target,
};
use super::ports::{
    AdmissionContext, AdmissionLease, BrokerAdmission, CustodyAdmission, CustodyAdmissionGrant, CustodyCallContext,
    TenantDirectory,
};
use super::{NativeBrokerPorts, store::acquisition_stream_id};
use crate::broker_credential_history::{CredentialHistoryStore, CredentialHistoryStoreError};
use crate::broker_material::{RecipientError, RecipientKeySource, verify_recipient};
use crate::{ReleaseCaller, RequesterXkey, TenantAccount};

/// The durable executor identity needed to reconstruct the original caller.
#[derive(Clone, Debug, PartialEq)]
pub struct CustodyExecutorQuery {
    pub tenant_id: NodeId,
    pub project: ProjectResourceParent,
    pub principal_id: PrincipalId,
}

/// The executor registration and tenant account that admitted the original
/// request.
#[derive(Clone, Debug, PartialEq)]
pub struct DurableExecutor {
    pub registration: ExecutorRegistration,
    pub tenant_account: TenantAccount,
}

/// Resolves an executor by durable acquisition identity.
///
/// `ExecutorRegistry` is transport-facing and requires a `ReleaseCaller`.
/// Custody has only the accepted recipient, so this narrower read must resolve
/// the same registration by tenant, project and principal, and return the
/// tenant account bound to that registration.
pub trait CustodyExecutorAuthority: Send + Sync {
    fn resolve(
        &self,
        query: CustodyExecutorQuery,
    ) -> impl Future<Output = Result<DurableExecutor, AdmissionError>> + Send;
}

/// Reads custody metadata in one immutable credential resource parent.
pub trait CustodyCredentialHistory: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn load(
        &self,
        parent: &CredentialResourceParent,
        secret_ref: &SecretRef,
    ) -> impl Future<Output = Result<Option<Credential>, Self::Error>> + Send;
}

/// Opens resource-parent-scoped views over a protected credential history backend.
pub struct ScopedCustodyCredentialHistory<S> {
    store: S,
}

impl<S> ScopedCustodyCredentialHistory<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

impl<S> CustodyCredentialHistory for ScopedCustodyCredentialHistory<S>
where
    S: Clone + StreamAppend<str> + StreamRead<str> + Send + Sync,
{
    type Error = CredentialHistoryStoreError;

    async fn load(
        &self,
        parent: &CredentialResourceParent,
        secret_ref: &SecretRef,
    ) -> Result<Option<Credential>, Self::Error> {
        let history = CredentialHistoryStore::new(self.store.clone(), parent.clone());
        Ok(history.load(secret_ref).await?.state.into_present())
    }
}

struct Shared<T>(Arc<T>);

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: InvocationEvidenceSource> InvocationEvidenceSource for Shared<T> {
    async fn acknowledgement(
        &self,
        query: InvocationQuery,
    ) -> Result<super::admission::InvocationEvidence, AdmissionError> {
        self.0.acknowledgement(query).await
    }
}

impl<T: GrantHistory> GrantHistory for Shared<T> {
    async fn grant(
        &self,
        reference: &trogonai_proto::connections::types::v1alpha1::ConnectionGrantRef,
    ) -> Result<super::admission::GrantObservation, AdmissionError> {
        self.0.grant(reference).await
    }
}

impl<T: PermitHistory> PermitHistory for Shared<T> {
    async fn permit(
        &self,
        reference: &trogonai_proto::policy::subjects::v1alpha1::PolicyRuleRef,
    ) -> Result<super::admission::PermitObservation, AdmissionError> {
        self.0.permit(reference).await
    }
}

impl<T: EgressPolicySource> EgressPolicySource for Shared<T> {
    async fn effective_egress(
        &self,
        query: super::admission::EgressQuery,
    ) -> Result<super::admission::EgressObservation, AdmissionError> {
        self.0.effective_egress(query).await
    }
}

impl<T: ConnectionStandingSource> ConnectionStandingSource for Shared<T> {
    async fn standing(
        &self,
        tenant_id: &NodeId,
        reference: &trogonai_proto::connections::types::v1alpha1::ConnectionRef,
    ) -> Result<super::admission::ConnectionStanding, AdmissionError> {
        self.0.standing(tenant_id, reference).await
    }
}

#[derive(Clone)]
struct VerifiedExecutor(ExecutorRegistration);

impl<T: ExecutorRegistry> ExecutorRegistry for Shared<T> {
    async fn registration(&self, caller: &ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
        self.0.registration(caller).await
    }
}

impl ExecutorRegistry for VerifiedExecutor {
    async fn registration(&self, _caller: &ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct DispatchedAcquisition {
    acquisition: Acquisition,
    reference: AcquisitionRef,
    tenant_id: NodeId,
    project: ProjectResourceParent,
    acceptance: AcquisitionAcceptance,
}

/// Production [`CustodyAdmission`] backed by the committed acquisition and
/// the native admission authority readers.
pub struct CommittedCustodyAdmission<S, I, X, G, P, E, C, R, H, T> {
    acquisitions: S,
    invocations: Arc<I>,
    executors: Arc<X>,
    grants: Arc<G>,
    permits: Arc<P>,
    egress: Arc<E>,
    standing: Arc<C>,
    recipients: Arc<R>,
    credentials: Arc<H>,
    tenants: T,
    clock: SystemClock,
    invocation_window: Duration,
}

impl<S, I, X, G, P, E, C, R, H, T> CommittedCustodyAdmission<S, I, X, G, P, E, C, R, H, T> {
    /// Wires the durable acquisition store and every authoritative reader.
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller supplies the independent custody authorities"
    )]
    pub fn new(
        acquisitions: S,
        invocations: I,
        executors: X,
        grants: G,
        permits: P,
        egress: E,
        standing: C,
        recipients: R,
        credentials: H,
        tenants: T,
    ) -> Self {
        Self {
            acquisitions,
            invocations: Arc::new(invocations),
            executors: Arc::new(executors),
            grants: Arc::new(grants),
            permits: Arc::new(permits),
            egress: Arc::new(egress),
            standing: Arc::new(standing),
            recipients: Arc::new(recipients),
            credentials: Arc::new(credentials),
            tenants,
            clock: SystemClock,
            invocation_window: DEFAULT_INVOCATION_WINDOW,
        }
    }
}

impl<S, I, X, G, P, E, C, R, H, T> CommittedCustodyAdmission<S, I, X, G, P, E, C, R, H, T> {
    /// Matches the invocation window used by the original `NativeAdmission`.
    pub fn with_invocation_window(mut self, window: Duration) -> Self {
        self.invocation_window = window;
        self
    }
}

impl<S, I, X, G, P, E, C, R, H, T> CommittedCustodyAdmission<S, I, X, G, P, E, C, R, H, T>
where
    I: InvocationEvidenceSource,
    X: ExecutorRegistry + CustodyExecutorAuthority,
    G: GrantHistory,
    P: PermitHistory,
    E: EgressPolicySource,
    C: ConnectionStandingSource,
{
    /// Uses the same live readers and invocation window for ingress and custody.
    pub fn into_native_ports<M, K>(
        self,
        material: M,
        key_policy: K,
    ) -> NativeBrokerPorts<impl BrokerAdmission<Lease = AdmissionLeaseState>, Self, M, K> {
        let admission = NativeAdmission::new(
            Shared(Arc::clone(&self.invocations)),
            Shared(Arc::clone(&self.executors)),
            Shared(Arc::clone(&self.grants)),
            Shared(Arc::clone(&self.permits)),
            Shared(Arc::clone(&self.egress)),
            Shared(Arc::clone(&self.standing)),
        )
        .with_invocation_window(self.invocation_window);
        NativeBrokerPorts {
            admission,
            custody_admission: self,
            material,
            key_policy,
        }
    }
}

impl<S, I, X, G, P, E, C, R, H, T> CustodyAdmission for CommittedCustodyAdmission<S, I, X, G, P, E, C, R, H, T>
where
    S: StreamRead<str> + Send + Sync,
    I: InvocationEvidenceSource,
    X: CustodyExecutorAuthority,
    G: GrantHistory,
    P: PermitHistory,
    E: EgressPolicySource,
    C: ConnectionStandingSource,
    R: RecipientKeySource,
    H: CustodyCredentialHistory,
    T: TenantDirectory,
{
    type Error = AdmissionError;

    async fn authorize(&self, context: &CustodyCallContext) -> Result<CustodyAdmissionGrant, Self::Error> {
        let initial = self.load_dispatched(context).await?;
        let durable_executor = self.executor(&initial).await?;
        let caller = original_caller(&durable_executor, &initial.acceptance)?;
        let request = request_from_acceptance(&initial.acceptance)?;
        let admission_context = AdmissionContext::new(
            caller,
            initial.reference.clone(),
            initial
                .acceptance
                .request_digest
                .as_option()
                .cloned()
                .ok_or_else(|| denied("request digest"))?,
        );
        let native = NativeAdmission::new(
            Shared(Arc::clone(&self.invocations)),
            VerifiedExecutor(durable_executor.registration.clone()),
            Shared(Arc::clone(&self.grants)),
            Shared(Arc::clone(&self.permits)),
            Shared(Arc::clone(&self.egress)),
            Shared(Arc::clone(&self.standing)),
        )
        .with_invocation_window(self.invocation_window);

        let admitted = native.admit(&admission_context, &request).await?;
        if admitted.acceptance != initial.acceptance {
            return Err(AdmissionError::Stale);
        }

        let recipient = self.registered_recipient(&initial.acceptance).await?;
        let generation = self.credential_generation(&initial).await?;

        native
            .reauthorize(&admission_context, &admitted.lease, &initial.acceptance)
            .await?;

        let current = self.load_dispatched(context).await?;
        if current.acquisition != initial.acquisition {
            return Err(AdmissionError::Stale);
        }
        if self.executor(&current).await? != durable_executor {
            return Err(AdmissionError::Stale);
        }
        if self.registered_recipient(&current.acceptance).await? != recipient {
            return Err(AdmissionError::Stale);
        }
        if self.credential_generation(&current).await? != generation {
            return Err(AdmissionError::Stale);
        }
        admitted.lease.require_live()?;
        if timestamp_reached(current.acceptance.deadline.as_option(), self.clock.system_time()) {
            return Err(denied("acceptance deadline"));
        }

        Ok(CustodyAdmissionGrant {
            acceptance: current.acceptance,
            credential_generation: generation,
        })
    }
}

impl<S, I, X, G, P, E, C, R, H, T> CommittedCustodyAdmission<S, I, X, G, P, E, C, R, H, T>
where
    S: StreamRead<str> + Send + Sync,
    X: CustodyExecutorAuthority,
    C: ConnectionStandingSource,
    R: RecipientKeySource,
    H: CustodyCredentialHistory,
    T: TenantDirectory,
{
    async fn load_dispatched(&self, context: &CustodyCallContext) -> Result<DispatchedAcquisition, AdmissionError> {
        let reference = context
            .operation
            .acquisition_ref
            .as_option()
            .cloned()
            .ok_or_else(|| denied("acquisition reference"))?;
        let operation_id = context
            .operation
            .credential_operation_id
            .as_option()
            .cloned()
            .ok_or_else(|| denied("operation id"))?;
        if operation_id.value.is_empty()
            || reference
                .acquisition_id
                .as_option()
                .is_none_or(|id| id.sha256.len() != 32)
        {
            return Err(denied("operation identity"));
        }
        let tenant_id = reference
            .tenant_id
            .as_option()
            .cloned()
            .ok_or_else(|| denied("tenant"))?;
        let project = reference
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| denied("project"))?;
        if project
            .project_id
            .as_option()
            .is_none_or(|project| project.value.is_empty())
        {
            return Err(denied("project"));
        }

        let stream_id = acquisition_stream_id(&reference).map_err(|_| denied("acquisition reference"))?;
        let state = read_acquisition(&self.acquisitions, &stream_id)
            .await
            .map_err(|_| AdmissionError::Unavailable)?
            .ok_or_else(|| denied("acquisition"))?;
        let acquisition = state.present().cloned().ok_or_else(|| denied("acquisition"))?;
        if acquisition.acquisition_ref.as_option() != Some(&reference) {
            return Err(denied("acquisition scope"));
        }
        match acquisition.phase.as_ref() {
            Some(Phase::Dispatched(dispatched)) if dispatched.as_ref() == &operation_id => {}
            _ => return Err(denied("dispatch phase")),
        }
        let acceptance = acquisition
            .acceptance
            .as_option()
            .cloned()
            .ok_or_else(|| denied("acceptance"))?;
        if acceptance.correlation_id.as_option() != Some(&context.correlation_id) {
            return Err(denied("correlation"));
        }
        validate_acceptance_shape(&reference, &project, &acceptance)?;
        Ok(DispatchedAcquisition {
            acquisition,
            reference,
            tenant_id,
            project,
            acceptance,
        })
    }

    async fn executor(&self, dispatch: &DispatchedAcquisition) -> Result<DurableExecutor, AdmissionError> {
        let recipient = dispatch
            .acceptance
            .recipient
            .as_option()
            .ok_or_else(|| denied("recipient"))?;
        let principal_id = recipient
            .principal_id
            .as_option()
            .cloned()
            .ok_or_else(|| denied("executor"))?;
        let executor = self
            .executors
            .resolve(CustodyExecutorQuery {
                tenant_id: dispatch.tenant_id.clone(),
                project: dispatch.project.clone(),
                principal_id: principal_id.clone(),
            })
            .await?;
        let registration = &executor.registration;
        let project_id = dispatch
            .project
            .project_id
            .as_option()
            .ok_or_else(|| denied("project"))?;
        if self
            .tenants
            .tenant_node(&executor.tenant_account)
            .await
            .map_err(|_| AdmissionError::Unavailable)?
            != dispatch.tenant_id
            || registration.tenant_id != dispatch.tenant_id
            || registration.principal_id != principal_id
            || registration.registration_revision == 0
            || registration.registration_revision != recipient.registration_revision
            || registration.recovery_fence == 0
            || registration.recovery_fence != recipient.recovery_fence
            || registration.reply_key_sha256.len() != 32
            || registration.reply_key_sha256 != recipient.reply_key_sha256
            || (!registration.project_scope.is_empty()
                && !registration
                    .project_scope
                    .iter()
                    .any(|allowed| allowed == &project_id.value))
            || registration
                .expires_at
                .is_some_and(|expires_at| expires_at <= self.clock.system_time())
        {
            return Err(denied("executor registration"));
        }
        Ok(executor)
    }

    async fn registered_recipient(
        &self,
        acceptance: &AcquisitionAcceptance,
    ) -> Result<(PrincipalId, u64, u64, RequesterXkey), AdmissionError> {
        let recipient = acceptance.recipient.as_option().ok_or_else(|| denied("recipient"))?;
        let registered = self.recipients.resolve(recipient).await.map_err(recipient_error)?;
        let observed = (
            registered.principal_id.clone(),
            registered.registration_revision,
            registered.recovery_fence,
            registered.xkey.clone(),
        );
        verify_recipient(recipient, registered).map_err(|_| denied("registered recipient"))?;
        Ok(observed)
    }

    async fn credential_generation(&self, dispatch: &DispatchedAcquisition) -> Result<u64, AdmissionError> {
        let acceptance = &dispatch.acceptance;
        let connection_ref = acceptance
            .connection_ref
            .as_option()
            .ok_or_else(|| denied("connection"))?;
        let role = acceptance
            .credential_role
            .as_option()
            .ok_or_else(|| denied("credential role"))?;
        let standing = self.standing.standing(&dispatch.tenant_id, connection_ref).await?;
        let connection = &standing.connection;
        if &connection.connection_ref != connection_ref
            || connection.stream_revision == 0
            || connection.lifecycle != trogonai_proto::connections::connections::v1alpha1::ConnectionLifecycle::Active
            || connection.authorization.authorization_generation != acceptance.authorization_generation
        {
            return Err(denied("role binding"));
        }
        let mut bindings = connection
            .authorization
            .bindings
            .iter()
            .filter(|binding| binding.role.as_option() == Some(role));
        let binding = bindings.next().ok_or_else(|| denied("role binding"))?;
        if bindings.next().is_some() || binding.binding_generation == 0 || binding.secret_ref.as_option().is_none() {
            return Err(denied("role binding"));
        }
        let method = acceptance
            .method
            .as_option()
            .and_then(|method| method.method.as_ref())
            .ok_or_else(|| denied("method"))?;
        let generation = match method {
            acquisition_method::Method::StaticCredential(static_method) => {
                if static_method.binding_generation != binding.binding_generation {
                    return Err(AdmissionError::Stale);
                }
                binding.binding_generation
            }
            acquisition_method::Method::StoredOauth(_) => {
                let secret_ref = binding
                    .secret_ref
                    .as_option()
                    .ok_or_else(|| denied("credential binding"))?;
                self.oauth_generation(connection_ref, secret_ref).await?
            }
            _ => return Err(denied("credential generation")),
        };
        if generation == 0 {
            return Err(denied("credential generation"));
        }
        if let Some(acquisition_purpose::Purpose::Replacement(replacement)) = acceptance
            .purpose
            .as_option()
            .and_then(|purpose| purpose.purpose.as_ref())
            && generation <= replacement.rejected_credential_generation
        {
            return Err(AdmissionError::Stale);
        }
        Ok(generation)
    }

    async fn oauth_generation(
        &self,
        connection: &ConnectionRef,
        secret_ref: &SecretRef,
    ) -> Result<u64, AdmissionError> {
        let (parent, subject) = credential_scope(connection)?;
        let credential = self
            .credentials
            .load(&parent, secret_ref)
            .await
            .map_err(|_| AdmissionError::Unavailable)?
            .ok_or_else(|| denied("credential history"))?;
        validate_oauth_metadata(&parent, &subject, secret_ref, &credential)
    }
}

fn validate_acceptance_shape(
    reference: &AcquisitionRef,
    project: &ProjectResourceParent,
    acceptance: &AcquisitionAcceptance,
) -> Result<(), AdmissionError> {
    let use_ref = acceptance.r#use.as_option().ok_or_else(|| denied("use"))?;
    let (_, grant_ref) = use_target(use_ref)?;
    if grant_ref.resource_parent.as_option() != Some(project)
        || acceptance
            .granted_use
            .as_option()
            .and_then(|granted| granted.grant_ref.as_option())
            != Some(grant_ref)
    {
        return Err(denied("grant scope"));
    }
    if acceptance
        .request_digest
        .as_option()
        .is_none_or(|digest| digest.algorithm != "sha256" || digest.value.len() != 32)
    {
        return Err(denied("request digest"));
    }
    let recipient = acceptance.recipient.as_option().ok_or_else(|| denied("recipient"))?;
    if recipient.principal_id.as_option().is_none()
        || recipient.registration_revision == 0
        || recipient.recovery_fence == 0
        || recipient.reply_key_sha256.len() != 32
        || acceptance.deadline.as_option().is_none()
    {
        return Err(denied("recipient"));
    }
    let purpose = acceptance.purpose.as_option().ok_or_else(|| denied("purpose"))?;
    match purpose.purpose.as_ref() {
        Some(acquisition_purpose::Purpose::Initial(_)) => {}
        Some(acquisition_purpose::Purpose::Replacement(replacement)) => {
            let original = replacement
                .original_acquisition_ref
                .as_option()
                .ok_or_else(|| denied("replacement"))?;
            if original.tenant_id.as_option() != reference.tenant_id.as_option()
                || original.resource_parent.as_option() != reference.resource_parent.as_option()
                || original.acquisition_id.as_option() == reference.acquisition_id.as_option()
                || replacement.rejected_credential_generation == 0
            {
                return Err(denied("replacement"));
            }
        }
        None => return Err(denied("purpose")),
    }
    Ok(())
}

fn credential_scope(
    connection: &ConnectionRef,
) -> Result<(CredentialResourceParent, CredentialConnectionSubject), AdmissionError> {
    let project = connection
        .resource_parent
        .as_option()
        .ok_or_else(|| denied("credential parent"))?;
    if connection.connection_id.as_option().is_none() {
        return Err(denied("credential subject"));
    }
    Ok((
        CredentialResourceParent {
            scope: Some(credential_resource_parent::Scope::Project(Box::new(project.clone()))),
        },
        CredentialConnectionSubject {
            resource_parent: connection.resource_parent.clone(),
            connection_id: connection.connection_id.clone(),
        },
    ))
}

fn validate_oauth_metadata(
    parent: &CredentialResourceParent,
    subject: &CredentialConnectionSubject,
    secret_ref: &SecretRef,
    credential: &Credential,
) -> Result<u64, AdmissionError> {
    let version = credential
        .current_version
        .as_option()
        .ok_or_else(|| denied("credential version"))?;
    let observed_subject = credential
        .subject
        .as_option()
        .and_then(|subject| subject.subject.as_ref());
    if credential.secret_ref.as_option() != Some(secret_ref)
        || credential.resource_parent.as_option() != Some(parent)
        || !matches!(observed_subject, Some(credential_subject::Subject::ConnectionRef(observed)) if observed.as_ref() == subject)
        || credential.kind.as_known() != Some(CredentialKind::OauthTokenSet)
        || credential.purpose.as_known() != Some(CredentialPurpose::Live)
        || credential.lifecycle.as_known() != Some(CredentialLifecycle::Active)
        || version.secret.as_option() != Some(secret_ref)
        || version.version == 0
        || credential
            .bundle
            .as_option()
            .and_then(|bundle| bundle.secret_version_ref.as_option())
            != Some(version)
        || credential.unsettled_refresh.as_option().is_some()
    {
        return Err(denied("credential metadata"));
    }
    credential
        .bundle_generation
        .filter(|generation| *generation > 0)
        .ok_or_else(|| denied("credential generation"))
}

fn original_caller(
    executor: &DurableExecutor,
    acceptance: &AcquisitionAcceptance,
) -> Result<ReleaseCaller, AdmissionError> {
    let principal = acceptance
        .recipient
        .as_option()
        .and_then(|recipient| recipient.principal_id.as_option())
        .ok_or_else(|| denied("executor"))?;
    ReleaseCaller::from_route_tokens(executor.tenant_account.as_str(), "service", &principal.value)
        .map_err(|_| denied("executor"))
}

fn recipient_error(error: RecipientError) -> AdmissionError {
    match error {
        RecipientError::NotFound => denied("registered recipient"),
        RecipientError::Unavailable => AdmissionError::Unavailable,
    }
}

fn timestamp_reached(timestamp: Option<&Timestamp>, now: SystemTime) -> bool {
    let Some(timestamp) = timestamp else {
        return true;
    };
    if timestamp.seconds < 0 || !(0..1_000_000_000).contains(&timestamp.nanos) {
        return true;
    }
    let at = UNIX_EPOCH.checked_add(Duration::new(timestamp.seconds as u64, timestamp.nanos as u32));
    at.is_none_or(|at| now >= at)
}

fn denied(reason: &'static str) -> AdmissionError {
    AdmissionError::Denied(reason)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex, PoisonError};

    use buffa::MessageField;
    use sha2::{Digest as _, Sha256};
    use trogon_decider_runtime::{
        AppendStreamRequest, AppendStreamResponse, CommandExecution, ReadFrom, ReadStreamRequest, ReadStreamResponse,
        StreamAppend, StreamEvent, StreamPosition, StreamRead, StreamWritePrecondition,
    };
    use trogonai_proto::connections::audit::v1alpha1::GrantedUse;
    use trogonai_proto::connections::types::v1alpha1::{
        AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialOperationId, Digest, InvocationId,
        ProxyBindingRef,
    };
    use trogonai_proto::projects::projects::v1alpha1::ProjectId;
    use trogonai_proto::secrets::broker::custody::v1alpha1::CustodyOperationRef;
    use trogonai_proto::secrets::broker::v1alpha1::{
        AcquisitionId, AcquisitionPurpose, AcquisitionRecipient, ConnectorCredentialUse, acquisition_purpose,
        connector_credential_use,
    };
    use trogonai_proto::secrets::credentials::state::v1alpha1::UnsettledRefresh;
    use trogonai_proto::secrets::credentials::v1alpha1::{CredentialSubject, TokenBundle};
    use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

    use super::*;
    use crate::broker::acquisition::{AcceptAcquisition, RecordDispatch, RecordOutcomeUnknown};
    use crate::broker::admission::UnavailableFacts;
    use crate::broker::admission::tests as admission_fixture;
    use crate::broker_material::RegisteredRecipient;

    struct NoExecutor;

    impl CustodyExecutorAuthority for NoExecutor {
        async fn resolve(&self, _query: CustodyExecutorQuery) -> Result<DurableExecutor, AdmissionError> {
            Err(AdmissionError::Unavailable)
        }
    }

    struct FixtureExecutors {
        facts: admission_fixture::FakeFacts,
        caller: ReleaseCaller,
    }

    impl ExecutorRegistry for FixtureExecutors {
        async fn registration(&self, caller: &ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
            self.facts.registration(caller).await
        }
    }

    impl CustodyExecutorAuthority for FixtureExecutors {
        async fn resolve(&self, _query: CustodyExecutorQuery) -> Result<DurableExecutor, AdmissionError> {
            Ok(DurableExecutor {
                registration: self.registration(&self.caller).await?,
                tenant_account: self.caller.tenant().clone(),
            })
        }
    }

    struct FixtureRecipient(RequesterXkey);

    impl RecipientKeySource for FixtureRecipient {
        async fn resolve(&self, recipient: &AcquisitionRecipient) -> Result<RegisteredRecipient, RecipientError> {
            Ok(RegisteredRecipient {
                principal_id: recipient
                    .principal_id
                    .as_option()
                    .cloned()
                    .ok_or(RecipientError::NotFound)?,
                registration_revision: 1,
                recovery_fence: 1,
                xkey: self.0.clone(),
            })
        }
    }

    struct FixtureCredentials;

    impl CustodyCredentialHistory for FixtureCredentials {
        type Error = Infallible;

        async fn load(
            &self,
            parent: &CredentialResourceParent,
            secret_ref: &SecretRef,
        ) -> Result<Option<Credential>, Self::Error> {
            Ok(Some(metadata(parent, secret_ref)))
        }
    }

    struct FixtureTenants(TenantAccount);

    impl TenantDirectory for FixtureTenants {
        type Error = AdmissionError;

        async fn tenant_node(&self, tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
            if tenant != &self.0 {
                return Err(AdmissionError::Unavailable);
            }
            Ok(admission_fixture::node("tenant-node"))
        }
    }

    struct NoRecipients;

    impl RecipientKeySource for NoRecipients {
        async fn resolve(&self, _recipient: &AcquisitionRecipient) -> Result<RegisteredRecipient, RecipientError> {
            Err(RecipientError::Unavailable)
        }
    }

    struct NoCredentials;

    impl CustodyCredentialHistory for NoCredentials {
        type Error = Infallible;

        async fn load(
            &self,
            _parent: &CredentialResourceParent,
            _secret_ref: &SecretRef,
        ) -> Result<Option<Credential>, Self::Error> {
            Ok(None)
        }
    }

    struct NoTenants;

    impl TenantDirectory for NoTenants {
        type Error = AdmissionError;

        async fn tenant_node(&self, _tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
            Err(AdmissionError::Unavailable)
        }
    }

    type TestAdmission = CommittedCustodyAdmission<
        TestStore,
        UnavailableFacts,
        NoExecutor,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        NoRecipients,
        NoCredentials,
        NoTenants,
    >;

    #[derive(Clone, Default)]
    struct TestStore(Arc<Mutex<HashMap<String, Vec<StreamEvent>>>>);

    #[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
    enum TestStoreError {
        #[error("stream moved")]
        Conflict,
    }

    impl StreamRead<str> for TestStore {
        type Error = TestStoreError;

        async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
            let events = self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(request.stream_id)
                .cloned()
                .unwrap_or_default();
            let current_position = events.last().map(|event| event.stream_position);
            let events = match request.from {
                ReadFrom::Beginning => events,
                ReadFrom::Position(position) => events
                    .into_iter()
                    .filter(|event| event.stream_position >= position)
                    .collect(),
            };
            Ok(ReadStreamResponse {
                current_position,
                events,
            })
        }
    }

    impl StreamAppend<str> for TestStore {
        type Error = TestStoreError;

        async fn append_stream(
            &self,
            request: AppendStreamRequest<'_, str>,
        ) -> Result<AppendStreamResponse, Self::Error> {
            let mut streams = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let events = streams.entry(request.stream_id.to_owned()).or_default();
            let current = events.last().map(|event| event.stream_position);
            let allowed = match request.stream_write_precondition {
                StreamWritePrecondition::Any => true,
                StreamWritePrecondition::StreamExists => current.is_some(),
                StreamWritePrecondition::NoStream => current.is_none(),
                StreamWritePrecondition::At(position) => current == Some(position),
            };
            if !allowed {
                return Err(TestStoreError::Conflict);
            }
            let mut position = current.map_or(0, StreamPosition::as_u64);
            for event in request.events {
                position += 1;
                events.push(StreamEvent {
                    stream_id: request.stream_id.to_owned(),
                    event,
                    stream_position: StreamPosition::try_new(position).map_err(|_| TestStoreError::Conflict)?,
                    recorded_at: Default::default(),
                });
            }
            let stream_position = StreamPosition::try_new(position).map_err(|_| TestStoreError::Conflict)?;
            Ok(AppendStreamResponse { stream_position })
        }
    }

    fn admission(store: TestStore) -> TestAdmission {
        CommittedCustodyAdmission::new(
            store,
            UnavailableFacts,
            NoExecutor,
            UnavailableFacts,
            UnavailableFacts,
            UnavailableFacts,
            UnavailableFacts,
            NoRecipients,
            NoCredentials,
            NoTenants,
        )
    }

    fn project(value: &str) -> ProjectResourceParent {
        ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: value.to_owned(),
            }),
        }
    }

    fn reference() -> AcquisitionRef {
        AcquisitionRef {
            tenant_id: MessageField::some(NodeId {
                value: "tenant-node".to_owned(),
            }),
            resource_parent: MessageField::some(project("execution")),
            acquisition_id: MessageField::some(AcquisitionId { sha256: vec![4; 32] }),
        }
    }

    fn grant_ref() -> ConnectionGrantRef {
        ConnectionGrantRef {
            grant_id: MessageField::some(ConnectionGrantId {
                value: "grant-1".to_owned(),
            }),
            resource_parent: MessageField::some(project("execution")),
        }
    }

    fn acceptance() -> AcquisitionAcceptance {
        AcquisitionAcceptance {
            r#use: MessageField::some(ConnectorCredentialUse {
                binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                    ProxyBindingRef {
                        grant_ref: MessageField::some(grant_ref()),
                        ..Default::default()
                    },
                ))),
            }),
            granted_use: MessageField::some(GrantedUse {
                grant_ref: MessageField::some(grant_ref()),
                ..Default::default()
            }),
            recipient: MessageField::some(AcquisitionRecipient {
                principal_id: MessageField::some(PrincipalId {
                    value: "executor-1".to_owned(),
                }),
                registration_revision: 1,
                recovery_fence: 1,
                reply_key_sha256: vec![7; 32],
            }),
            correlation_id: MessageField::some(AuditCorrelationId {
                value: "correlation-1".to_owned(),
            }),
            invocation_id: MessageField::some(InvocationId {
                value: "invocation-1".to_owned(),
            }),
            request_digest: MessageField::some(Digest {
                algorithm: "sha256".to_owned(),
                value: vec![3; 32],
            }),
            deadline: MessageField::some(Timestamp {
                seconds: 4_000_000_000,
                ..Default::default()
            }),
            purpose: MessageField::some(AcquisitionPurpose {
                purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
            }),
            ..Default::default()
        }
    }

    fn operation() -> CustodyOperationRef {
        CustodyOperationRef {
            acquisition_ref: MessageField::some(reference()),
            credential_operation_id: MessageField::some(CredentialOperationId {
                value: "custody-1".to_owned(),
            }),
        }
    }

    fn context() -> CustodyCallContext {
        CustodyCallContext {
            operation: operation(),
            correlation_id: AuditCorrelationId {
                value: "correlation-1".to_owned(),
            },
        }
    }

    async fn append<C>(store: &TestStore, command: &C)
    where
        C: trogon_decider::Decider<
                StreamId = str,
                State = crate::broker::acquisition::AcquisitionState,
                Event = crate::broker::codec::AcquisitionEvent,
            > + Sync,
    {
        CommandExecution::new(store, command).execute().await.expect("append");
    }

    #[tokio::test]
    async fn only_the_exact_dispatched_operation_is_admitted() {
        let store = TestStore::default();
        let stream_id = acquisition_stream_id(&reference()).expect("stream id");
        append(
            &store,
            &AcceptAcquisition {
                stream_id: stream_id.clone(),
                acquisition_ref: reference(),
                acceptance: acceptance(),
            },
        )
        .await;
        append(
            &store,
            &RecordDispatch {
                stream_id: stream_id.clone(),
                acquisition_ref: reference(),
                credential_operation_id: CredentialOperationId {
                    value: "custody-1".to_owned(),
                },
            },
        )
        .await;
        let admission = admission(store.clone());
        assert!(admission.load_dispatched(&context()).await.is_ok());

        let mut wrong = context();
        wrong.operation.credential_operation_id = MessageField::some(CredentialOperationId {
            value: "custody-2".to_owned(),
        });
        assert!(admission.load_dispatched(&wrong).await.is_err());

        append(
            &store,
            &RecordOutcomeUnknown {
                stream_id,
                acquisition_ref: reference(),
                credential_operation_id: CredentialOperationId {
                    value: "custody-1".to_owned(),
                },
            },
        )
        .await;
        assert!(admission.load_dispatched(&context()).await.is_err());
    }

    #[tokio::test]
    async fn native_ports_recheck_registered_executor_before_custody() {
        let store = TestStore::default();
        let key = RequesterXkey::parse(&nkeys::XKey::new().public_key()).expect("reply key");
        let mut fixture = admission_fixture::fixture();
        fixture.executor.reply_key_sha256 = Sha256::digest(key.as_str().as_bytes()).to_vec();
        let facts = admission_fixture::FakeFacts::new(fixture);
        let ingress = admission_fixture::context();
        let ports = CommittedCustodyAdmission::new(
            store.clone(),
            facts.clone(),
            FixtureExecutors {
                facts: facts.clone(),
                caller: ingress.caller().clone(),
            },
            facts.clone(),
            facts.clone(),
            facts.clone(),
            facts.clone(),
            FixtureRecipient(key),
            FixtureCredentials,
            FixtureTenants(ingress.caller().tenant().clone()),
        )
        .with_invocation_window(Duration::from_secs(120))
        .into_native_ports(UnavailableFacts, UnavailableFacts);
        let request = admission_fixture::request();
        let admitted = ports
            .admission
            .admit(&ingress, &request)
            .await
            .expect("ingress admission");
        let acquisition_ref = ingress.acquisition_ref().clone();
        let stream_id = acquisition_stream_id(&acquisition_ref).expect("stream id");
        let credential_operation_id = CredentialOperationId {
            value: "custody-1".to_owned(),
        };
        append(
            &store,
            &AcceptAcquisition {
                stream_id: stream_id.clone(),
                acquisition_ref: acquisition_ref.clone(),
                acceptance: admitted.acceptance.clone(),
            },
        )
        .await;
        append(
            &store,
            &RecordDispatch {
                stream_id,
                acquisition_ref: acquisition_ref.clone(),
                credential_operation_id: credential_operation_id.clone(),
            },
        )
        .await;
        let dispatch = CustodyCallContext {
            operation: CustodyOperationRef {
                acquisition_ref: MessageField::some(acquisition_ref),
                credential_operation_id: MessageField::some(credential_operation_id),
            },
            correlation_id: request.correlation_id.as_option().cloned().expect("correlation"),
        };
        let grant = ports
            .custody_admission
            .authorize(&dispatch)
            .await
            .expect("custody admission");
        assert_eq!(grant.acceptance, admitted.acceptance);
        assert_eq!(grant.credential_generation, 3);

        facts.update(|fixture| fixture.executor.recovery_fence += 1);
        assert!(ports.custody_admission.authorize(&dispatch).await.is_err());
    }

    fn metadata(parent: &CredentialResourceParent, secret_ref: &SecretRef) -> Credential {
        let (_, subject) = credential_scope(&admission_fixture::connection_ref()).expect("fixture credential scope");
        let version = SecretVersionRef {
            secret: MessageField::some(secret_ref.clone()),
            version: 1,
        };
        Credential {
            secret_ref: MessageField::some(secret_ref.clone()),
            resource_parent: MessageField::some(parent.clone()),
            subject: MessageField::some(CredentialSubject {
                subject: Some(credential_subject::Subject::ConnectionRef(Box::new(subject))),
            }),
            kind: CredentialKind::OauthTokenSet.into(),
            purpose: CredentialPurpose::Live.into(),
            lifecycle: CredentialLifecycle::Active.into(),
            current_version: MessageField::some(version.clone()),
            bundle: MessageField::some(TokenBundle {
                secret_version_ref: MessageField::some(version),
                ..Default::default()
            }),
            bundle_generation: Some(3),
            ..Default::default()
        }
    }

    #[test]
    fn oauth_generation_uses_live_metadata_only() {
        let secret_ref = SecretRef {
            id: "secret-1".to_owned(),
        };
        let (parent, subject) =
            credential_scope(&admission_fixture::connection_ref()).expect("fixture credential scope");
        assert_eq!(
            validate_oauth_metadata(&parent, &subject, &secret_ref, &metadata(&parent, &secret_ref)),
            Ok(3)
        );

        let mut unsettled = metadata(&parent, &secret_ref);
        unsettled.unsettled_refresh = MessageField::some(UnsettledRefresh {
            expected_bundle_generation: 3,
            fence: 1,
            ..Default::default()
        });
        assert!(validate_oauth_metadata(&parent, &subject, &secret_ref, &unsettled).is_err());

        let mut stale = metadata(&parent, &secret_ref);
        stale.bundle_generation = Some(0);
        assert!(validate_oauth_metadata(&parent, &subject, &secret_ref, &stale).is_err());

        let mut other_subject = subject.clone();
        other_subject.connection_id = MessageField::default();
        assert!(
            validate_oauth_metadata(&parent, &other_subject, &secret_ref, &metadata(&parent, &secret_ref)).is_err()
        );
    }
}
