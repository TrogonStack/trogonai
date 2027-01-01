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
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use super::acquisition::Acquisition;
use buffa_types::google::protobuf::Timestamp;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionRef, CredentialResourceParent, PrincipalId, ProjectResourceParent, credential_resource_parent,
};
use trogonai_credential_broker_proto::state::v1alpha1::acquisition::Phase;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionEvidence, AcquisitionRef, acquisition_method, acquisition_purpose,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialConnectionSubject, CredentialKind, CredentialLifecycle, CredentialPurpose, credential_subject,
};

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
#[derive(Clone)]
pub struct ScopedCustodyCredentialHistory<S> {
    store: S,
}

impl<S> ScopedCustodyCredentialHistory<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub fn for_parent(&self, parent: CredentialResourceParent) -> CredentialHistoryStore<S>
    where
        S: Clone,
    {
        CredentialHistoryStore::new(self.store.clone(), parent)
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
        let history = self.for_parent(parent.clone());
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
        reference: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef,
    ) -> Result<super::admission::GrantObservation, AdmissionError> {
        self.0.grant(reference).await
    }
}

impl<T: PermitHistory> PermitHistory for Shared<T> {
    async fn permit(
        &self,
        reference: &trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef,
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
        reference: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionRef,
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
    acceptance: AcquisitionEvidence,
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

        let recipient = self.registered_recipient(&initial).await?;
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
        if self.registered_recipient(&current).await? != recipient {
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
        dispatch: &DispatchedAcquisition,
    ) -> Result<(PrincipalId, u64, u64, RequesterXkey), AdmissionError> {
        let recipient = dispatch
            .acceptance
            .recipient
            .as_option()
            .ok_or_else(|| denied("recipient"))?;
        let registered = self
            .recipients
            .resolve_recipient(&dispatch.reference, recipient)
            .await
            .map_err(recipient_error)?;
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
            || connection.lifecycle != trogonai_connections_proto::connections::v1alpha1::ConnectionLifecycle::Active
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
    acceptance: &AcquisitionEvidence,
) -> Result<(), AdmissionError> {
    let use_ref = acceptance.r#use.as_option().ok_or_else(|| denied("use"))?;
    let (_, grant_ref) = use_target(use_ref)?;
    if grant_ref.resource_parent.as_option() != Some(project)
        || super::admission::accepted_grant(acceptance, reference.tenant_id.as_option()) != Some(grant_ref)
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
    acceptance: &AcquisitionEvidence,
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
mod tests;
